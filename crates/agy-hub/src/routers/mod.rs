pub mod agent_peers;
pub mod operator_unix;
pub mod remote_tcp;

use std::collections::{BTreeMap, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use agy_core::model_catalog::{
    SwitchDecision, evaluate_model_switch, is_non_reasoning_orchestrator_id,
};
use agy_core::quota::primary_remaining_pct;
use agy_core::security::validate_worktree_slug;
use agy_core::server_config::{
    AUTO_COMPACT_MAX_TOKENS, AUTO_COMPACT_MIN_TOKENS, PiAgyConfig, save_pi_agy_config_to_path,
};
use agy_protocol::config_dto::PublicRuntimeConfig;
use agy_protocol::session::{
    AttachmentPayload, BtwTab, ChatMessage, EffortLevel, ElicitationReplyAction,
    ElicitationReplyRequest, GitSummary, LifecycleState, MarginPreview, MessageRole,
    PermissionMode, PromptDelivery, ProviderKind, SessionDetailEnvelope, SessionId, SessionPhase,
    SessionSummaryLite, ToastAction, ToastRecord, ToastSeverity,
};
use agy_protocol::triage::{TriageActor, TriageBucket, TriageMeta};
use agy_protocol::wire::{
    ActionReplyRequest, AgyCommandRequest, AgyCommandResponse, BootstrapResponse, BtwActionRequest,
    BtwActionResponse, CreateSessionRequest, DialogReplyRequest, FolderCandidateDto,
    HubEnvelope, HubPayload, MarkReadRequest, OpenWebChatRequest, PatchSessionModelRequest,
    PatchTriageRequest, PeerSessionView, RenameSessionRequest, ResolveLaunchCwdRequest,
    SendPromptRequest, SetCapabilitiesRequest, WorkspaceActionRequest, WorkspaceActionResponse,
};
use axum::extract::{Extension, Path as AxumPath, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::Json;
use futures_util::stream::{self, Stream};
use serde::{Deserialize, Serialize};
use tokio::sync::{broadcast, oneshot};

use crate::domain::auth::PeerTokenClaims;
use crate::domain::folders::{
    discover_project_folders, filter_and_augment_folders, resolve_launch_cwd,
};
use crate::domain::toast_engine::ToastSideEffect;
use crate::domain::triage::{TriageDag, TriagePatchError};
use crate::providers::acp::{configure_child_safety, kill_process_group, resolve_agy_agent_command};
use crate::providers::acp_worker::{AcpPromptJob, AcpSessionInit, MAX_QUEUED_PROMPTS};
use crate::providers::gemini_web::{
    GwChatBinding, fetch_web_chat_messages, list_web_chats, save_chat_bindings_0600,
};
use crate::store::meta_store::SessionMetaEntry;
use crate::store::transcript_store::is_valid_session_filename;
use crate::{
    AppContext, SSE_KEEPALIVE_SECS, UNDO_ARCHIVE_TTL_MS, abort_session_runtime,
    cleanup_session_dialogs_and_elicitations, format_prompt_display_text, maybe_resume_working,
    now_ms,
};

struct SseClientGuard {
    counter: Arc<AtomicUsize>,
    notify: Arc<tokio::sync::Notify>,
}

impl Drop for SseClientGuard {
    fn drop(&mut self) {
        self.counter.fetch_sub(1, Ordering::SeqCst);
        self.notify.notify_waiters();
    }
}

#[derive(Deserialize)]
pub(crate) struct EventsQuery {
    since: Option<String>,
}

fn parse_cursor(raw: &str) -> Option<(u64, u64)> {
    let (ep, sq) = raw.split_once(':')?;
    Some((ep.parse().ok()?, sq.parse().ok()?))
}

fn make_sse_event(env: &HubEnvelope) -> Event {
    let json = serde_json::to_string(env).unwrap_or_else(|_| "{}".to_string());
    Event::default().id(env.sse_id()).data(json)
}

pub(crate) async fn health(State(ctx): State<AppContext>) -> Json<serde_json::Value> {
    let now = now_ms();
    let meta = ctx.meta_store.read();
    let bg_tasks: Vec<_> = meta
        .sessions
        .values()
        .flat_map(|r| r.bg_tasks.clone())
        .collect();
    Json(serde_json::json!({
        "ok": true,
        "status": "ok",
        "hub_epoch": meta.hub_epoch,
        "seq": meta.seq,
        "sessions": meta.sessions.len(),
        "active_turns": meta.active_turns_count(),
        "active_sse_clients": ctx.active_sse_clients.load(Ordering::SeqCst),
        "pending_dialogs": meta.toast_engine.pending_dialogs_count(),
        "pending_elicitations": meta.toast_engine.pending_elicitations_count(),
        "bg_tasks": bg_tasks,
        "pending_undos": meta.toast_engine.pending_undos_count(now),
    }))
}

pub(crate) async fn bootstrap(State(ctx): State<AppContext>) -> Json<BootstrapResponse> {
    let now = now_ms();
    let meta = ctx.meta_store.read();
    Json(BootstrapResponse {
        hub_epoch: meta.hub_epoch,
        snapshot_seq: meta.seq,
        sessions: meta.all_summaries_lite(),
        models: meta.models.clone(),
        pinned_model_ids: meta.pinned_model_ids.clone(),
        quota: meta.quota.clone(),
        active_toasts: meta.toast_engine.active_stack(now),
        toast_inbox: meta.toast_engine.inbox(),
        pending_dialogs: meta.toast_engine.pending_dialogs(),
        pending_elicitations: meta.toast_engine.pending_elicitations(),
        web_chats: meta.web_chats.clone(),
        available_commands: meta.available_commands.clone(),
        saved_model_efforts: meta.catalog_slices.saved_model_efforts.clone(),
        runtime_config: PublicRuntimeConfig::from(&meta.runtime_config),
    })
}

pub(crate) async fn events_sse(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
    Query(query): Query<EventsQuery>,
) -> Sse<impl Stream<Item = Result<Event, std::convert::Infallible>>> {
    let cursor_str = query.since.or_else(|| {
        headers
            .get("last-event-id")
            .and_then(|v| v.to_str().ok())
            .map(ToOwned::to_owned)
    });

    let (preamble, rx, notify, hub_epoch, shutdown_rx) = {
        let meta = ctx.meta_store.read();
        let rx = meta.tx.subscribe();
        let shutdown_rx = ctx.shutdown_tx.subscribe();
        let hub_epoch = meta.hub_epoch;
        let latest_seq = meta.seq;
        let oldest_seq = meta.oldest_retained_seq();
        let mut preamble = Vec::new();

        if let Some(raw) = cursor_str.as_deref() {
            match parse_cursor(raw) {
                Some((ep, since_seq)) if ep == hub_epoch => {
                    let too_old = match oldest_seq {
                        Some(oldest) => since_seq.saturating_add(1) < oldest,
                        None => since_seq < latest_seq,
                    };
                    if too_old || since_seq > latest_seq {
                        preamble.push(HubEnvelope {
                            hub_epoch,
                            seq: latest_seq,
                            payload: HubPayload::SnapshotRequired {
                                hub_epoch,
                                latest_seq,
                            },
                        });
                    } else {
                        for env in &meta.replay {
                            if env.seq > since_seq {
                                preamble.push(env.clone());
                            }
                        }
                    }
                }
                _ => {
                    preamble.push(HubEnvelope {
                        hub_epoch,
                        seq: latest_seq,
                        payload: HubPayload::SnapshotRequired {
                            hub_epoch,
                            latest_seq,
                        },
                    });
                }
            }
        }
        (preamble, rx, meta.idle_notify.clone(), hub_epoch, shutdown_rx)
    };

    ctx.active_sse_clients.fetch_add(1, Ordering::SeqCst);
    let guard = SseClientGuard {
        counter: ctx.active_sse_clients.clone(),
        notify,
    };

    let meta_arc = ctx.meta_store.clone();
    let s = stream::unfold(
        (VecDeque::from(preamble), rx, shutdown_rx, guard, meta_arc, hub_epoch),
        |(mut pre, mut rx, mut shutdown_rx, guard, meta_arc, hub_epoch)| async move {
            if *shutdown_rx.borrow() {
                return None;
            }
            if let Some(env) = pre.pop_front() {
                return Some((
                    Ok(make_sse_event(&env)),
                    (pre, rx, shutdown_rx, guard, meta_arc, hub_epoch),
                ));
            }
            tokio::select! {
                _ = shutdown_rx.changed() => None,
                recv = rx.recv() => match recv {
                    Ok(env) => Some((
                        Ok(make_sse_event(&env)),
                        (pre, rx, shutdown_rx, guard, meta_arc, hub_epoch),
                    )),
                    Err(broadcast::error::RecvError::Lagged(_)) => {
                        let latest_seq = meta_arc.read().seq;
                        let snap = HubEnvelope {
                            hub_epoch,
                            seq: latest_seq,
                            payload: HubPayload::SnapshotRequired {
                                hub_epoch,
                                latest_seq,
                            },
                        };
                        Some((
                            Ok(make_sse_event(&snap)),
                            (pre, rx, shutdown_rx, guard, meta_arc, hub_epoch),
                        ))
                    }
                    Err(broadcast::error::RecvError::Closed) => None,
                },
            }
        },
    );

    Sse::new(s).keep_alive(KeepAlive::new().interval(Duration::from_secs(SSE_KEEPALIVE_SECS)))
}

pub(crate) async fn create_session_operator(
    State(ctx): State<AppContext>,
    Json(req): Json<CreateSessionRequest>,
) -> Response {
    create_session_inner(ctx, req, true).await
}

pub(crate) async fn create_session_remote(
    State(ctx): State<AppContext>,
    Json(req): Json<CreateSessionRequest>,
) -> Response {
    if req.organizer_triage {
        return (
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({ "error": "organizer_triage requires local operator socket" })),
        )
            .into_response();
    }
    create_session_inner(ctx, req, false).await
}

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

async fn create_session_inner(
    ctx: AppContext,
    req: CreateSessionRequest,
    allow_organizer_triage: bool,
) -> Response {
    if req.organizer_triage && !allow_organizer_triage {
        return (
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({ "error": "organizer_triage forbidden on remote surface" })),
        )
            .into_response();
    }
    if let Some(slug) = req.auto_worktree_slug.as_deref()
        && let Err(msg) = validate_worktree_slug(slug)
    {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": msg })),
        )
            .into_response();
    }

    let canon_cwd = match fs::canonicalize(&req.cwd) {
        Ok(p) if p.is_dir() => p,
        _ => {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({ "error": "cwd must be an existing directory" })),
            )
                .into_response();
        }
    };
    {
        let meta = ctx.meta_store.read();
        if let Some(ref mid) = req.model_id
            && meta.find_model(mid).is_none()
        {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({ "error": "unknown model_id" })),
            )
                .into_response();
        }
    }

    // Validate parent_id and snapshot parent messages before creating any worktree or child transcript.
    let parent_msgs: Vec<ChatMessage> = if let Some(ref pid) = req.parent_id {
        let psid = SessionId::from(pid.as_str());
        if !is_valid_session_filename(psid.as_str()) {
            return (
                StatusCode::NOT_FOUND,
                Json(serde_json::json!({ "error": "parent session not found" })),
            )
                .into_response();
        }
        let exists = ctx.meta_store.read().sessions.contains_key(&psid);
        if !exists {
            return (
                StatusCode::NOT_FOUND,
                Json(serde_json::json!({ "error": "parent session not found" })),
            )
                .into_response();
        }
        match ctx.transcript_store.snapshot_messages(&psid).await {
            Ok(msgs) => msgs,
            Err(e) => {
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(serde_json::json!({ "error": e.to_string() })),
                )
                    .into_response();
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
            resolve_auto_worktree_dest(&canon_cwd, &ctx.worktrees_dir, slug).await;
        if let Some(wt_parent) = dest.parent()
            && let Err(e) = fs::create_dir_all(wt_parent)
        {
            return (
                StatusCode::CONFLICT,
                Json(serde_json::json!({ "error": format!("worktree dir creation failed: {e}") })),
            )
                .into_response();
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
                return (
                    StatusCode::CONFLICT,
                    Json(serde_json::json!({
                        "error": if err_txt.is_empty() { "git worktree add failed".to_string() } else { err_txt }
                    })),
                )
                    .into_response();
            }
            Err(e) => {
                return (
                    StatusCode::CONFLICT,
                    Json(serde_json::json!({ "error": format!("git exec failed: {e}") })),
                )
                    .into_response();
            }
        }
    }

    let child_id = {
        let mut meta = ctx.meta_store.write();
        SessionId::from(meta.alloc_id("sess"))
    };
    let child_t_arc = match ctx.transcript_store.get_or_load(&child_id).await {
        Ok(a) => a,
        Err(e) => {
            if let Some((dest, branch)) = created_worktree.take() {
                cleanup_auto_worktree(&canon_cwd, &dest, &branch).await;
            }
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": e.to_string() })),
            )
                .into_response();
        }
    };
    let mut child_t_guard = child_t_arc.lock().await;

    let commit_res = (|| {
        let mut meta = ctx.meta_store.write();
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
        Some((summary, Some(persisted)))
    })();
    let Some((summary_res, persisted_opt)) = commit_res else {
        drop(child_t_guard);
        let _ = ctx.transcript_store.remove_session_transcript(&child_id).await;
        if let Some((dest, branch)) = created_worktree.take() {
            cleanup_auto_worktree(&canon_cwd, &dest, &branch).await;
        }
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": "parent session not found" })),
        )
            .into_response();
    };

    for m in &parent_msgs {
        child_t_guard.fold_message(m.clone());
    }
    drop(child_t_guard);

    if !parent_msgs.is_empty() {
        let _ = ctx
            .transcript_store
            .append_messages(&child_id, &parent_msgs)
            .await;
    }
    if let Some(p) = persisted_opt {
        ctx.persist_meta_snapshot(&p);
    }
    (StatusCode::CREATED, Json(summary_res)).into_response()
}

pub(crate) async fn get_session(
    State(ctx): State<AppContext>,
    AxumPath(id): AxumPath<String>,
) -> Response {
    if !is_valid_session_filename(&id) {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": "not found" })),
        )
            .into_response();
    }
    let sid = SessionId::from(id.as_str());
    if !ctx.meta_store.read().sessions.contains_key(&sid) {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": "not found" })),
        )
            .into_response();
    }
    let t_arc = match ctx.transcript_store.get_or_load(&sid).await {
        Ok(a) => a,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": e.to_string() })),
            )
                .into_response();
        }
    };
    let t_guard = t_arc.lock().await;
    let meta_cut = {
        let meta = ctx.meta_store.read();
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
        let _ = ctx.transcript_store.remove_session_transcript(&sid).await;
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": "not found" })),
        )
            .into_response();
    };
    let messages = t_guard.snapshot_messages();
    drop(t_guard);

    let full_margin = ctx.load_margin_for_session(acp_sid.as_deref());
    let cursor = format!("{hub_epoch}:{snapshot_seq}");
    let envelope = SessionDetailEnvelope {
        hub_epoch,
        snapshot_seq,
        summary,
        messages,
        btw_tabs,
        active_btw_tab,
        full_margin,
    };
    let mut resp = (StatusCode::OK, Json(envelope)).into_response();
    if let Ok(val) = axum::http::HeaderValue::from_str(&cursor) {
        resp.headers_mut().insert("x-agy-snapshot-seq", val);
    }
    resp
}

pub(crate) async fn get_session_margin(
    State(ctx): State<AppContext>,
    AxumPath(id): AxumPath<String>,
) -> Response {
    let sid = SessionId::from(id.as_str());
    let acp_sid = {
        let meta = ctx.meta_store.read();
        let Some(entry) = meta.sessions.get(&sid) else {
            return (
                StatusCode::NOT_FOUND,
                Json(serde_json::json!({ "error": "not found" })),
            )
                .into_response();
        };
        entry.acp_session_id.clone()
    };

    let full_margin = ctx.load_margin_for_session(acp_sid.as_deref());
    let preview = full_margin.to_preview();

    let (changed, persisted_opt) = {
        let mut rt_guard = ctx.session_runtime.lock().unwrap_or_else(|e| e.into_inner());
        let rt = rt_guard.entry(sid.clone()).or_default();
        let margin_changed = rt.last_margin_emitted.as_ref() != Some(&full_margin);
        if margin_changed {
            rt.last_margin_emitted = Some(full_margin.clone());
        }
        drop(rt_guard);

        let mut meta = ctx.meta_store.write();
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
        let persisted = if preview_changed {
            Some(meta.to_persisted_meta_file())
        } else {
            None
        };
        (margin_changed || preview_changed, persisted)
    };
    let _ = changed;
    if let Some(p) = persisted_opt {
        ctx.persist_meta_snapshot(&p);
    }

    (StatusCode::OK, Json(full_margin)).into_response()
}

#[derive(Deserialize)]
pub(crate) struct DeleteSessionQuery {
    expected_rev: Option<u64>,
    #[serde(default)]
    only_if_empty: bool,
}

pub(crate) async fn delete_session(
    State(ctx): State<AppContext>,
    AxumPath(id): AxumPath<String>,
    Query(query): Query<DeleteSessionQuery>,
) -> Response {
    let sid = SessionId::from(id.as_str());
    let now = now_ms();

    let (acp_sid, child_pid, gw_cancel_tx, persisted, cfg_to_save, inbox) = {
        let mut meta = ctx.meta_store.write();
        let Some(entry) = meta.sessions.get(&sid) else {
            return (
                StatusCode::NOT_FOUND,
                Json(serde_json::json!({ "error": "not found" })),
            )
                .into_response();
        };
        let acp_sid = entry.acp_session_id.clone();

        if let Some(exp) = query.expected_rev
            && exp != entry.rev
        {
            let latest = entry.to_summary_lite(&meta.toast_engine);
            return (
                StatusCode::CONFLICT,
                Json(serde_json::json!({
                    "error": "rev_mismatch",
                    "latest": latest,
                })),
            )
                .into_response();
        }

        if query.only_if_empty
            && !(entry.message_count == 0 && !entry.touched && entry.phase == SessionPhase::Idle)
        {
            let latest = entry.to_summary_lite(&meta.toast_engine);
            return (
                StatusCode::CONFLICT,
                Json(serde_json::json!({
                    "error": "session_not_empty",
                    "latest": latest,
                })),
            )
                .into_response();
        }

        let (child_pid, gw_cancel_tx) = abort_session_runtime(&ctx, &sid);
        cleanup_session_dialogs_and_elicitations(&ctx, &mut meta, &id, now);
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
        (acp_sid, child_pid, gw_cancel_tx, persisted, cfg_to_save, inbox)
    };

    if let Some(ref cid) = acp_sid {
        ctx.disk_cache.invalidate_session(cid);
    }

    if let Some(pid) = child_pid {
        kill_process_group(pid);
    }
    if let Some(tx) = gw_cancel_tx {
        let _ = tx.send(true);
    }
    ctx.session_runtime
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&sid);
    let removed_binding = {
        let mut bindings = ctx.chat_bindings.lock().unwrap_or_else(|e| e.into_inner());
        bindings.remove(&id).is_some().then(|| bindings.clone())
    };
    if let Some(bindings) = removed_binding {
        let _ = save_chat_bindings_0600(&ctx.state_dir, &bindings);
    }
    ctx.persist_inbox_snapshot(&inbox);
    ctx.persist_meta_snapshot(&persisted);
    if cfg_to_save.is_some() {
        ctx.persist_latest_runtime_config();
    }
    let _ = ctx.transcript_store.remove_session_transcript(&sid).await;
    let mgr = ctx.acp_manager();
    let sid_str = id;
    tokio::spawn(async move {
        mgr.close_session(&sid_str).await;
    });
    (StatusCode::OK, Json(serde_json::json!({ "deleted": true }))).into_response()
}

pub(crate) async fn mark_session_read(
    State(ctx): State<AppContext>,
    AxumPath(id): AxumPath<String>,
    Json(req): Json<MarkReadRequest>,
) -> Response {
    let sid = SessionId::from(id.as_str());
    let now = now_ms();
    let (summary, persisted_opt) = {
        let mut meta = ctx.meta_store.write();
        let Some(summary) = meta.mark_session_read(&sid, req.up_to_seq, now) else {
            return (
                StatusCode::NOT_FOUND,
                Json(serde_json::json!({ "error": "not found" })),
            )
                .into_response();
        };
        let persisted = meta.flush_pending.then(|| meta.to_persisted_meta_file());
        (summary, persisted)
    };
    if let Some(p) = persisted_opt {
        ctx.persist_meta_snapshot(&p);
    }
    (StatusCode::OK, Json(summary)).into_response()
}

pub(crate) async fn rename_session(
    State(ctx): State<AppContext>,
    AxumPath(id): AxumPath<String>,
    Json(req): Json<RenameSessionRequest>,
) -> Response {
    let trimmed = req.title.trim();
    if trimmed.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": "title must not be empty" })),
        )
            .into_response();
    }
    let sid = SessionId::from(id.as_str());
    let now = now_ms();
    let (summary, persisted) = {
        let mut meta = ctx.meta_store.write();
        {
            let Some(entry) = meta.sessions.get_mut(&sid) else {
                return StatusCode::NOT_FOUND.into_response();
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
    ctx.persist_meta_snapshot(&persisted);
    (StatusCode::OK, Json(summary)).into_response()
}

pub(crate) async fn archive_session(
    State(ctx): State<AppContext>,
    AxumPath(id): AxumPath<String>,
) -> Response {
    let sid = SessionId::from(id.as_str());
    let now = now_ms();
    let (summary, child_pid, gw_cancel_tx, was_working, persisted, cfg_to_save, inbox) = {
        let mut meta = ctx.meta_store.write();
        let Some(existing) = meta.sessions.get(&sid) else {
            return (
                StatusCode::NOT_FOUND,
                Json(serde_json::json!({ "error": "not found" })),
            )
                .into_response();
        };
        let was_working = matches!(
            existing.phase,
            SessionPhase::Working | SessionPhase::WaitingInput
        );
        let (child_pid, gw_cancel_tx) = abort_session_runtime(&ctx, &sid);
        if let Some(entry) = meta.sessions.get_mut(&sid) {
            entry.queued_prompts.clear();
            if was_working {
                entry.phase = SessionPhase::Aborted;
                entry.started_work_at_ms = None;
                entry.busy_step = None;
            }
        }
        if was_working {
            cleanup_session_dialogs_and_elicitations(&ctx, &mut meta, &id, now);
        }

        let undo_token = meta.alloc_id("undo");
        let Some(summary) = meta.archive_session(&sid, now) else {
            return StatusCode::NOT_FOUND.into_response();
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
        let mgr = ctx.acp_manager();
        tokio::spawn(async move {
            mgr.cancel_or_steer(&id).await;
        });
    }
    ctx.persist_inbox_snapshot(&inbox);
    ctx.persist_meta_snapshot(&persisted);
    if cfg_to_save.is_some() {
        ctx.persist_latest_runtime_config();
    }
    (StatusCode::OK, Json(summary)).into_response()
}

pub(crate) async fn unarchive_session(
    State(ctx): State<AppContext>,
    AxumPath(id): AxumPath<String>,
) -> Response {
    let sid = SessionId::from(id.as_str());
    let now = now_ms();
    let (summary, persisted, cfg_to_save) = {
        let mut meta = ctx.meta_store.write();
        let Some(summary) = meta.unarchive_session(&sid, now) else {
            return (
                StatusCode::NOT_FOUND,
                Json(serde_json::json!({ "error": "not found" })),
            )
                .into_response();
        };
        let prev_len = meta.runtime_config.session_mux.archived_sessions.len();
        meta.runtime_config
            .session_mux
            .archived_sessions
            .retain(|s| s != &id);
        let cfg_to_save = (meta.runtime_config.session_mux.archived_sessions.len() != prev_len)
            .then(|| meta.runtime_config.clone());
        let persisted = meta.to_persisted_meta_file();
        (summary, persisted, cfg_to_save)
    };
    ctx.persist_meta_snapshot(&persisted);
    if cfg_to_save.is_some() {
        ctx.persist_latest_runtime_config();
    }
    (StatusCode::OK, Json(summary)).into_response()
}

pub(crate) async fn send_prompt(
    State(ctx): State<AppContext>,
    AxumPath(id): AxumPath<String>,
    Json(req): Json<SendPromptRequest>,
) -> Response {
    if !is_valid_session_filename(&id) {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": "not found" })),
        )
            .into_response();
    }
    if req.attachments.len() > 4 {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": "too many attachments (max 4)" })),
        )
            .into_response();
    }
    let total_att_bytes: usize = req.attachments.iter().map(|a| a.base64_data.len()).sum();
    if total_att_bytes > 14_000_000 {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": "attachments exceed 14MB limit" })),
        )
            .into_response();
    }

    let sid = SessionId::from(id.as_str());
    if !ctx.meta_store.read().sessions.contains_key(&sid) {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": "not found" })),
        )
            .into_response();
    }
    let has_acp = match &ctx.acp_bin_override {
        Some(p) => !p.as_os_str().is_empty(),
        None => resolve_agy_agent_command().is_some(),
    };

    // Strict SessionTranscript -> MetaStore lock order.
    let t_arc = match ctx.transcript_store.get_or_load(&sid).await {
        Ok(a) => a,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": e.to_string() })),
            )
                .into_response();
        }
    };
    let mut t_guard = t_arc.lock().await;
    let current_msg_count = t_guard.messages.len();
    let expected_turns = t_guard
        .messages
        .iter()
        .filter(|m| m.role == MessageRole::User)
        .count();

    enum PromptAction {
        Gw {
            summary: SessionSummaryLite,
            seq_now: u64,
            asst_msg_id: String,
            model_id: String,
            binding: GwChatBinding,
            hist: Vec<ChatMessage>,
            attachments: Vec<AttachmentPayload>,
            new_msgs: Vec<ChatMessage>,
            persisted: crate::store::meta_store::PersistedMetaFile,
        },
        Acp {
            summary: SessionSummaryLite,
            seq_now: u64,
            init: AcpSessionInit,
            job: AcpPromptJob,
            steer_cancel: bool,
            new_msgs: Vec<ChatMessage>,
            persisted: crate::store::meta_store::PersistedMetaFile,
            inbox: Option<Vec<ToastRecord>>,
        },
        Mock {
            summary: SessionSummaryLite,
            seq_now: u64,
            new_msgs: Vec<ChatMessage>,
            persisted: crate::store::meta_store::PersistedMetaFile,
            inbox: Option<Vec<ToastRecord>>,
        },
    }

    let action = {
        let now = now_ms();
        let mut meta = ctx.meta_store.write();
        let Some(cur_entry) = meta.sessions.get(&sid).cloned() else {
            return (
                StatusCode::NOT_FOUND,
                Json(serde_json::json!({ "error": "not found" })),
            )
                .into_response();
        };

        if cur_entry.lifecycle.is_archived() {
            return (
                StatusCode::CONFLICT,
                Json(serde_json::json!({ "error": "session_archived" })),
            )
                .into_response();
        }

        // Idempotent retry check (empty client_msg_id skips dedup!).
        if !req.client_msg_id.trim().is_empty()
            && let Some(prev_seq) = meta.check_client_msg_dedup(&sid, &req.client_msg_id)
        {
            let summary = cur_entry.to_summary_lite(&meta.toast_engine);
            return (
                StatusCode::ACCEPTED,
                Json(serde_json::json!({
                    "session": summary,
                    "seq": prev_seq,
                    "deduplicated": true,
                })),
            )
                .into_response();
        }

        let cur_slug = cur_entry.effective_provider_slug().to_string();
        let cur_canonical = format!("{cur_slug}/{}", cur_entry.model_id);
        let model = if meta
            .models
            .iter()
            .any(|m| m.canonical_key().eq_ignore_ascii_case(&cur_canonical))
        {
            meta.resolve_model(&cur_canonical)
        } else {
            meta.resolve_model(&cur_entry.model_id)
        };

        if cur_entry.provider == ProviderKind::External || model.provider == ProviderKind::External
        {
            let slug = if cur_entry.provider == ProviderKind::External {
                cur_slug
            } else {
                model.provider_slug().to_string()
            };
            let tid = meta.alloc_id("tst");
            let ev = meta.toast_engine.upsert(ToastRecord {
                id: tid,
                dedupe_key: Some(format!("ext-unsupported:{slug}")),
                session_id: Some(id.clone()),
                severity: ToastSeverity::Warning,
                title: format!("Provider '{slug}' unsupported in agy-hub"),
                body: "Switch to an Antigravity or Gemini Web model to send prompts.".into(),
                progress_pct: None,
                repeat_count: 1,
                actions: Vec::new(),
                created_at_ms: now,
                updated_at_ms: now,
                expires_at_ms: Some(now + 5_000),
                resolved: false,
            });
            let inbox = meta.toast_engine.inbox();
            meta.emit(HubPayload::Toast { event: ev });
            meta.idle_notify.notify_waiters();
            drop(meta);
            ctx.persist_inbox_snapshot(&inbox);
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({
                    "error": "external_provider_unsupported",
                    "provider": slug,
                })),
            )
                .into_response();
        }

        if let Some(ref gk) = model.quota_group_key
            && let Some((0, _)) = primary_remaining_pct(&meta.quota, gk)
        {
            let tid = meta.alloc_id("tst");
            let ev = meta.toast_engine.upsert(ToastRecord {
                id: tid,
                dedupe_key: Some(format!("quota-zero:{gk}")),
                session_id: Some(id.clone()),
                severity: ToastSeverity::Warning,
                title: format!("{} quota exhausted (0%)", model.name),
                body: "Switch to a model with remaining capacity".into(),
                progress_pct: None,
                repeat_count: 1,
                actions: vec![ToastAction {
                    id: "switch_model".into(),
                    label: "Switch model".into(),
                    hotkey_hint: Some("alt+p".into()),
                    dialog_request_id: None,
                    undo_token: None,
                }],
                created_at_ms: now,
                updated_at_ms: now,
                expires_at_ms: None,
                resolved: false,
            });
            let inbox = meta.toast_engine.inbox();
            meta.emit(HubPayload::Toast { event: ev });
            meta.idle_notify.notify_waiters();
            drop(meta);
            ctx.persist_inbox_snapshot(&inbox);
            return (
                StatusCode::CONFLICT,
                Json(serde_json::json!({ "error": "quota_exhausted" })),
            )
                .into_response();
        }

        let msg_id = meta.alloc_id("msg");
        let assistant_msg_id = meta.alloc_id("msg");
        let auto_compact_cfg = meta.runtime_config.auto_compact.clone();
        let is_gw = model.provider == ProviderKind::GeminiWebTasks;
        let use_acp_worker = !is_gw && has_acp;
        let is_busy = matches!(
            cur_entry.phase,
            SessionPhase::Working | SessionPhase::WaitingInput
        );

        let mut steer_cancel = false;
        if is_busy {
            if use_acp_worker && req.delivery == PromptDelivery::ImmediateOrQueue {
                let (queued_list, depth_err) = {
                    let mut rt_guard = ctx.session_runtime.lock().unwrap_or_else(|e| e.into_inner());
                    let rt = rt_guard.entry(sid.clone()).or_default();
                    if rt.queued_prompts.len() >= MAX_QUEUED_PROMPTS {
                        (Vec::new(), true)
                    } else {
                        rt.queued_prompts.push_back(AcpPromptJob {
                            message_id: assistant_msg_id,
                            text: req.text,
                            attachments: req.attachments,
                            is_compact: false,
                        });
                        let list = rt
                            .queued_prompts
                            .iter()
                            .map(|j| format_prompt_display_text(&j.text, &j.attachments).1)
                            .collect();
                        (list, false)
                    }
                };
                if depth_err {
                    let tid = meta.alloc_id("tst");
                    let ev = meta.toast_engine.upsert(ToastRecord {
                        id: tid,
                        dedupe_key: Some(format!("queue-full:{id}")),
                        session_id: Some(id.clone()),
                        severity: ToastSeverity::Warning,
                        title: "Prompt queue full (max 16)".into(),
                        body: "Wait for a running prompt to finish before queueing more.".into(),
                        progress_pct: None,
                        repeat_count: 1,
                        actions: Vec::new(),
                        created_at_ms: now,
                        updated_at_ms: now,
                        expires_at_ms: Some(now + 5_000),
                        resolved: false,
                    });
                    let inbox = meta.toast_engine.inbox();
                    meta.emit(HubPayload::Toast { event: ev });
                    drop(meta);
                    ctx.persist_inbox_snapshot(&inbox);
                    return (
                        StatusCode::TOO_MANY_REQUESTS,
                        Json(serde_json::json!({ "error": "prompt queue full" })),
                    )
                        .into_response();
                }
                {
                    let entry = meta.sessions.get_mut(&sid).unwrap();
                    entry.queued_prompts = queued_list;
                    entry.rev = entry.rev.saturating_add(1);
                }
                let summary = meta.to_summary_lite(&sid).unwrap();
                meta.emit(HubPayload::SessionUpsert {
                    session: summary.clone(),
                });
                let seq_now = meta.seq;
                if !req.client_msg_id.trim().is_empty() {
                    meta.record_client_msg_dedup(sid.clone(), req.client_msg_id, seq_now);
                }
                let depth = summary.queued_prompts.len();
                return (
                    StatusCode::ACCEPTED,
                    Json(serde_json::json!({
                        "session": summary,
                        "queued": true,
                        "queue_depth": depth,
                        "seq": seq_now,
                    })),
                )
                    .into_response();
            } else if use_acp_worker && req.delivery == PromptDelivery::SteerInterrupt {
                steer_cancel = true;
                {
                    let mut rt_guard = ctx.session_runtime.lock().unwrap_or_else(|e| e.into_inner());
                    if let Some(rt) = rt_guard.get_mut(&sid) {
                        rt.queued_prompts.clear();
                        rt.compact_gate.deferred_post_compact = None;
                    }
                }
                if let Some(entry) = meta.sessions.get_mut(&sid) {
                    entry.queued_prompts.clear();
                }
                cleanup_session_dialogs_and_elicitations(&ctx, &mut meta, &id, now);
            } else {
                return (
                    StatusCode::CONFLICT,
                    Json(serde_json::json!({ "error": "turn already active" })),
                )
                    .into_response();
            }
        }

        let (att_label, display_text) = format_prompt_display_text(&req.text, &req.attachments);
        let user_msg = ChatMessage {
            id: msg_id,
            role: MessageRole::User,
            text: display_text.clone(),
            thought: None,
            created_at_ms: now,
            tool_calls: Vec::new(),
            is_recovered: false,
        };

        let entry = meta.sessions.get_mut(&sid).unwrap();
        if !entry.touched {
            let title_src = if req.text.trim().is_empty() && !att_label.is_empty() {
                att_label.as_str()
            } else {
                req.text.as_str()
            };
            entry.title = title_src.chars().take(48).collect();
        }
        entry.touched = true;
        entry.phase = SessionPhase::Working;
        entry.started_work_at_ms = Some(now);
        entry.updated_at_ms = now;
        entry.last_message_preview = Some(display_text);
        entry.rev = entry.rev.saturating_add(1);
        if entry.triage.alert.take().is_some() {
            entry.triage.rev = entry.triage.rev.saturating_add(1);
            entry.triage.updated_at_ms = now;
        }

        let session_cwd = entry.cwd.clone();
        let turn_model_id = entry.model_id.clone();
        let turn_effort = entry.effective_effort;
        let turn_mode = entry.mode;
        let acp_sid = entry.acp_session_id.clone();
        let organizer_triage = entry.organizer_triage;
        let provider_kind = entry.provider;
        let context_tokens = entry.context_tokens;

        if is_gw {
            let asst_msg = ChatMessage {
                id: assistant_msg_id.clone(),
                role: MessageRole::Assistant,
                text: String::new(),
                thought: None,
                created_at_ms: now,
                tool_calls: Vec::new(),
                is_recovered: false,
            };
            entry.message_count = current_msg_count + 2;
            let summary = meta.to_summary_lite(&sid).unwrap();
            meta.emit(HubPayload::MessageAppended {
                session_id: id.clone(),
                message: user_msg.clone(),
            });
            meta.emit(HubPayload::MessageAppended {
                session_id: id.clone(),
                message: asst_msg.clone(),
            });
            meta.emit(HubPayload::SessionUpsert {
                session: summary.clone(),
            });
            let seq_now = meta.seq;
            if !req.client_msg_id.trim().is_empty() {
                meta.record_client_msg_dedup(sid.clone(), req.client_msg_id, seq_now);
            }
            meta.mark_dirty(true);
            let persisted = meta.to_persisted_meta_file();
            meta.idle_notify.notify_waiters();

            {
                let mut rt_guard = ctx.session_runtime.lock().unwrap_or_else(|e| e.into_inner());
                let rt = rt_guard.entry(sid.clone()).or_default();
                rt.active_prompt_msg_id = Some(assistant_msg_id.clone());
            }
            let binding = ctx
                .chat_bindings
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get(&id)
                .cloned()
                .unwrap_or_else(|| GwChatBinding {
                    session_id: id.clone(),
                    gw_session_id: format!("gw-{id}"),
                    active_cid: None,
                    last_request_id: None,
                    synced_message_count: 0,
                    account: None,
                });

            let mut hist = t_guard.snapshot_messages();
            hist.push(user_msg.clone());
            hist.push(asst_msg.clone());

            PromptAction::Gw {
                summary,
                seq_now,
                asst_msg_id: assistant_msg_id,
                model_id: turn_model_id,
                binding,
                hist,
                attachments: req.attachments,
                new_msgs: vec![user_msg, asst_msg],
                persisted,
            }
        } else if use_acp_worker {
            let raw_job = AcpPromptJob {
                message_id: assistant_msg_id.clone(),
                text: req.text,
                attachments: req.attachments,
                is_compact: false,
            };
            let compact_msg_id = format!("cmp-{assistant_msg_id}");
            let (job, intercepted) = {
                let mut rt_guard = ctx.session_runtime.lock().unwrap_or_else(|e| e.into_inner());
                let rt = rt_guard.entry(sid.clone()).or_default();
                let (job, intercepted) = rt.compact_gate.intercept_prompt(
                    raw_job,
                    &auto_compact_cfg,
                    provider_kind,
                    context_tokens,
                    compact_msg_id,
                );
                rt.active_prompt_msg_id = Some(job.message_id.clone());
                (job, intercepted)
            };
            let emitted_user_msg = if intercepted {
                entry.last_message_preview = Some("/compact".to_string());
                ChatMessage {
                    text: "/compact".to_string(),
                    ..user_msg
                }
            } else {
                user_msg
            };
            let active_asst_id = job.message_id.clone();
            let asst_msg = ChatMessage {
                id: active_asst_id,
                role: MessageRole::Assistant,
                text: String::new(),
                thought: None,
                created_at_ms: now,
                tool_calls: Vec::new(),
                is_recovered: false,
            };
            entry.message_count = current_msg_count + 2;
            let summary = meta.to_summary_lite(&sid).unwrap();
            meta.emit(HubPayload::MessageAppended {
                session_id: id.clone(),
                message: emitted_user_msg.clone(),
            });
            meta.emit(HubPayload::MessageAppended {
                session_id: id.clone(),
                message: asst_msg.clone(),
            });
            meta.emit(HubPayload::SessionUpsert {
                session: summary.clone(),
            });
            let seq_now = meta.seq;
            if !req.client_msg_id.trim().is_empty() {
                meta.record_client_msg_dedup(sid.clone(), req.client_msg_id, seq_now);
            }
            meta.mark_dirty(true);
            let persisted = meta.to_persisted_meta_file();
            meta.idle_notify.notify_waiters();

            let (peers_sock_path, peer_token, peer_auth_tag) =
                ctx.mint_worker_peer_env(&sid, acp_sid.clone(), organizer_triage);
            let init = AcpSessionInit {
                session_id: id.clone(),
                cwd: PathBuf::from(&session_cwd),
                existing_acp_session_id: acp_sid,
                expected_user_turns: expected_turns,
                model_id: turn_model_id,
                effort: turn_effort,
                mode: turn_mode,
                peers_sock_path,
                peer_token,
                peer_auth_tag,
            };
            PromptAction::Acp {
                summary,
                seq_now,
                init,
                job,
                steer_cancel,
                new_msgs: vec![emitted_user_msg, asst_msg],
                persisted,
                inbox: steer_cancel.then(|| meta.toast_engine.inbox()),
            }
        } else {
            let mut new_msgs = vec![user_msg.clone()];
            let mut diag_msg_opt = None;
            let mut diag_text_opt = None;
            if ctx.warn_missing_acp_bin {
                let text =
                    "Antigravity ACP binary ('agy') not found on PATH or ~/.local/bin/agy."
                        .to_string();
                let diag_msg = ChatMessage {
                    id: assistant_msg_id,
                    role: MessageRole::Assistant,
                    text: text.clone(),
                    thought: None,
                    created_at_ms: now,
                    tool_calls: Vec::new(),
                    is_recovered: false,
                };
                entry.last_message_preview = Some(text.clone());
                new_msgs.push(diag_msg.clone());
                diag_msg_opt = Some(diag_msg);
                diag_text_opt = Some(text);
            }
            entry.message_count = current_msg_count + new_msgs.len();
            let summary = meta.to_summary_lite(&sid).unwrap();
            meta.emit(HubPayload::MessageAppended {
                session_id: id.clone(),
                message: user_msg,
            });
            let mut inbox_opt = None;
            if let (Some(diag_msg), Some(text)) = (diag_msg_opt, diag_text_opt) {
                meta.emit(HubPayload::MessageAppended {
                    session_id: id.clone(),
                    message: diag_msg,
                });
                let tid = meta.alloc_id("tst");
                let ev = meta.toast_engine.upsert(ToastRecord {
                    id: tid,
                    dedupe_key: Some(format!("missing-acp-bin:{id}")),
                    session_id: Some(id.clone()),
                    severity: ToastSeverity::Warning,
                    title: "Antigravity ACP binary not found".into(),
                    body: text,
                    progress_pct: None,
                    repeat_count: 1,
                    actions: Vec::new(),
                    created_at_ms: now,
                    updated_at_ms: now,
                    expires_at_ms: Some(now + 8_000),
                    resolved: false,
                });
                meta.emit(HubPayload::Toast { event: ev });
                inbox_opt = Some(meta.toast_engine.inbox());
            }
            meta.emit(HubPayload::SessionUpsert {
                session: summary.clone(),
            });
            let seq_now = meta.seq;
            if !req.client_msg_id.trim().is_empty() {
                meta.record_client_msg_dedup(sid.clone(), req.client_msg_id, seq_now);
            }
            meta.mark_dirty(true);
            let persisted = meta.to_persisted_meta_file();
            meta.idle_notify.notify_waiters();
            PromptAction::Mock {
                summary,
                seq_now,
                new_msgs,
                persisted,
                inbox: inbox_opt,
            }
        }
    };

    match action {
        PromptAction::Gw {
            summary,
            seq_now,
            asst_msg_id,
            model_id,
            binding,
            hist,
            attachments,
            new_msgs,
            persisted,
        } => {
            for m in &new_msgs {
                t_guard.fold_message(m.clone());
            }
            drop(t_guard);
            ctx.append_transcript_if_exists(&sid, &new_msgs).await;
            ctx.persist_meta_snapshot(&persisted);
            ctx.spawn_gw_turn(id, asst_msg_id, model_id, binding, hist, attachments);
            (
                StatusCode::ACCEPTED,
                Json(serde_json::json!({ "session": summary, "seq": seq_now })),
            )
                .into_response()
        }
        PromptAction::Acp {
            summary,
            seq_now,
            init,
            job,
            steer_cancel,
            new_msgs,
            persisted,
            inbox,
        } => {
            for m in &new_msgs {
                t_guard.fold_message(m.clone());
            }
            drop(t_guard);
            ctx.append_transcript_if_exists(&sid, &new_msgs).await;
            if let Some(inb) = inbox {
                ctx.persist_inbox_snapshot(&inb);
            }
            ctx.persist_meta_snapshot(&persisted);
            ctx.spawn_acp_turn_with_steer(init, job, steer_cancel);
            (
                StatusCode::ACCEPTED,
                Json(serde_json::json!({ "session": summary, "seq": seq_now })),
            )
                .into_response()
        }
        PromptAction::Mock {
            summary,
            seq_now,
            new_msgs,
            persisted,
            inbox,
        } => {
            for m in &new_msgs {
                t_guard.fold_message(m.clone());
            }
            drop(t_guard);
            ctx.append_transcript_if_exists(&sid, &new_msgs).await;
            ctx.persist_meta_snapshot(&persisted);
            if let Some(inb) = inbox {
                ctx.persist_inbox_snapshot(&inb);
            }
            ctx.spawn_mock_turn(id);
            (
                StatusCode::ACCEPTED,
                Json(serde_json::json!({ "session": summary, "seq": seq_now })),
            )
                .into_response()
        }
    }
}

pub(crate) async fn cancel_turn(
    State(ctx): State<AppContext>,
    AxumPath(id): AxumPath<String>,
) -> Response {
    let sid = SessionId::from(id.as_str());
    let now = now_ms();
    let (summary, child_pid, gw_cancel_tx, persisted, inbox) = {
        let mut meta = ctx.meta_store.write();
        let Some(existing) = meta.sessions.get(&sid) else {
            return (
                StatusCode::NOT_FOUND,
                Json(serde_json::json!({ "error": "not found" })),
            )
                .into_response();
        };
        let has_runtime_work = {
            let rt_guard = ctx.session_runtime.lock().unwrap_or_else(|e| e.into_inner());
            rt_guard.get(&sid).is_some_and(|rt| {
                rt.active_turn.is_some()
                    || rt.active_prompt_msg_id.is_some()
                    || rt.gw_cancel_tx.is_some()
                    || !rt.queued_prompts.is_empty()
            })
        };
        let is_settled_or_archived = existing.lifecycle.is_archived()
            || matches!(
                existing.phase,
                SessionPhase::Idle | SessionPhase::Aborted | SessionPhase::Failed
            );
        if is_settled_or_archived && !has_runtime_work && existing.queued_prompts.is_empty() {
            let had_pending = meta.toast_engine.has_pending_prompt(&id);
            let summary = existing.to_summary_lite(&meta.toast_engine);
            let inbox_opt = if had_pending {
                cleanup_session_dialogs_and_elicitations(&ctx, &mut meta, &id, now);
                meta.idle_notify.notify_waiters();
                Some(meta.toast_engine.inbox())
            } else {
                None
            };
            drop(meta);
            if let Some(inb) = inbox_opt {
                ctx.persist_inbox_snapshot(&inb);
            }
            return (StatusCode::OK, Json(summary)).into_response();
        }
        let (child_pid, gw_cancel_tx) = abort_session_runtime(&ctx, &sid);
        if let Some(entry) = meta.sessions.get_mut(&sid) {
            entry.phase = SessionPhase::Aborted;
            entry.started_work_at_ms = None;
            entry.busy_step = None;
            entry.queued_prompts.clear();
            entry.rev = entry.rev.saturating_add(1);
            entry.updated_at_ms = now;
        }
        cleanup_session_dialogs_and_elicitations(&ctx, &mut meta, &id, now);
        let summary = meta.sessions[&sid].to_summary_lite(&meta.toast_engine);
        meta.emit(HubPayload::SessionUpsert {
            session: summary.clone(),
        });
        let _ = TriageDag::settle_on_blocker_failed_or_aborted(&mut meta, &sid, now);
        meta.mark_dirty(true);
        meta.idle_notify.notify_waiters();
        let persisted = meta.to_persisted_meta_file();
        let inbox = meta.toast_engine.inbox();
        (summary, child_pid, gw_cancel_tx, persisted, inbox)
    };
    if let Some(pid) = child_pid {
        kill_process_group(pid);
    }
    if let Some(tx) = gw_cancel_tx {
        let _ = tx.send(true);
    }
    ctx.persist_inbox_snapshot(&inbox);
    ctx.persist_meta_snapshot(&persisted);
    let mgr = ctx.acp_manager();
    tokio::spawn(async move {
        mgr.cancel_or_steer(&id).await;
    });
    (StatusCode::OK, Json(summary)).into_response()
}

pub(crate) async fn patch_model(
    State(ctx): State<AppContext>,
    AxumPath(id): AxumPath<String>,
    Json(req): Json<PatchSessionModelRequest>,
) -> Response {
    let sid = SessionId::from(id.as_str());
    let now = now_ms();

    let result = {
        let mut meta = ctx.meta_store.write();
        let current_seq = meta.seq;
        let Some(cur_entry) = meta.sessions.get(&sid).cloned() else {
            return (
                StatusCode::NOT_FOUND,
                Json(serde_json::json!({ "error": "not found" })),
            )
                .into_response();
        };

        if let Some(exp) = req.expected_rev
            && exp != cur_entry.rev
        {
            let latest = cur_entry.to_summary_lite(&meta.toast_engine);
            return (
                StatusCode::CONFLICT,
                Json(serde_json::json!({
                    "error": "rev_mismatch",
                    "latest": latest,
                })),
            )
                .into_response();
        }

        if let Some(ref mid) = req.model_id
            && meta.find_model(mid).is_none()
        {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({ "error": "unknown model_id" })),
            )
                .into_response();
        }

        let cur_summary = cur_entry.to_summary_lite(&meta.toast_engine);
        let next_lock = match req.locked {
            Some(true) => Some("user".to_string()),
            Some(false) => None,
            None => cur_summary.model_locked_by.clone(),
        };

        let wants_model_change = req.model_id.as_deref().is_some_and(|mid| {
            if let Some(target) = meta.find_model(mid) {
                target.id != cur_summary.model_id
                    || target.provider_slug() != cur_summary.effective_provider_slug()
            } else {
                mid != cur_summary.model_id
            }
        });
        let wants_effort_change = req
            .desired_effort
            .is_some_and(|eff| eff != cur_summary.desired_effort);
        let needs_switch_eval =
            wants_model_change || wants_effort_change || req.force_interrupt_expected_seq.is_some();

        let mut push_model_and_effort = false;
        let mut force_aborted = false;
        let mut child_pid_to_kill = None;
        let mut gw_tx_to_cancel = None;

        if needs_switch_eval {
            let mut eval_summary = cur_summary.clone();
            if req.locked == Some(false) {
                eval_summary.model_locked_by = None;
            } else {
                eval_summary.model_locked_by = next_lock.clone();
            }
            let target_id = req.model_id.clone().unwrap_or_else(|| {
                format!(
                    "{}/{}",
                    cur_summary.effective_provider_slug(),
                    cur_summary.model_id
                )
            });
            let target_model = meta.resolve_model(&target_id);
            let desired_effort = req.desired_effort.unwrap_or(cur_summary.desired_effort);
            let quota_clone = meta.quota.clone();

            let decision = match evaluate_model_switch(
                &eval_summary,
                &target_model,
                desired_effort,
                &quota_clone,
                current_seq,
                req.force_interrupt_expected_seq,
            ) {
                Ok(d) => d,
                Err("stale_expected_seq") => {
                    return (
                        StatusCode::CONFLICT,
                        Json(serde_json::json!({
                            "error": "stale_expected_seq",
                            "current_seq": current_seq,
                        })),
                    )
                        .into_response();
                }
                Err(other) => {
                    return (
                        StatusCode::BAD_REQUEST,
                        Json(serde_json::json!({ "error": other })),
                    )
                        .into_response();
                }
            };

            match decision {
                SwitchDecision::BlockedLocked { locked_by } => {
                    let tid = meta.alloc_id("tst");
                    let ev = meta.toast_engine.upsert(ToastRecord {
                        id: tid,
                        dedupe_key: Some(format!("lock-warn:{id}")),
                        session_id: Some(id.clone()),
                        severity: ToastSeverity::Warning,
                        title: "Model is locked".into(),
                        body: format!("Locked by {locked_by} (press Alt+K to unlock)"),
                        progress_pct: None,
                        repeat_count: 1,
                        actions: Vec::new(),
                        created_at_ms: now,
                        updated_at_ms: now,
                        expires_at_ms: Some(now + 4_000),
                        resolved: false,
                    });
                    let inbox = meta.toast_engine.inbox();
                    meta.emit(HubPayload::Toast { event: ev });
                    drop(meta);
                    ctx.persist_inbox_snapshot(&inbox);
                    return (
                        StatusCode::CONFLICT,
                        Json(serde_json::json!({ "error": "model_locked", "locked_by": locked_by })),
                    )
                        .into_response();
                }
                SwitchDecision::BlockedQuotaZero { model_id } => {
                    let tid = meta.alloc_id("tst");
                    let ev = meta.toast_engine.upsert(ToastRecord {
                        id: tid,
                        dedupe_key: Some(format!("quota-zero:{model_id}")),
                        session_id: Some(id.clone()),
                        severity: ToastSeverity::Warning,
                        title: format!("{} quota exhausted (0%)", target_model.name),
                        body: "Pick another model with remaining capacity".into(),
                        progress_pct: None,
                        repeat_count: 1,
                        actions: Vec::new(),
                        created_at_ms: now,
                        updated_at_ms: now,
                        expires_at_ms: Some(now + 5_000),
                        resolved: false,
                    });
                    let inbox = meta.toast_engine.inbox();
                    meta.emit(HubPayload::Toast { event: ev });
                    drop(meta);
                    ctx.persist_inbox_snapshot(&inbox);
                    return (
                        StatusCode::CONFLICT,
                        Json(serde_json::json!({ "error": "quota_zero", "model_id": model_id })),
                    )
                        .into_response();
                }
                SwitchDecision::QueuedNextTurn(mut queued) => {
                    queued.model_id = target_model.canonical_key();
                    let entry = meta.sessions.get_mut(&sid).unwrap();
                    if target_model.has_reasoning()
                        && !is_non_reasoning_orchestrator_id(&target_model.id)
                    {
                        entry.desired_effort = desired_effort;
                    } else {
                        queued.desired_effort = entry.desired_effort;
                        queued.effective_effort = entry.effective_effort;
                    }
                    entry.queued_switch = Some(queued);
                }
                SwitchDecision::AppliedImmediate {
                    model_id,
                    effective_effort,
                } => {
                    push_model_and_effort = true;
                    if req.force_interrupt_expected_seq.is_some()
                        && matches!(
                            meta.sessions[&sid].phase,
                            SessionPhase::Working | SessionPhase::WaitingInput
                        )
                    {
                        let (cpid, gtx) = abort_session_runtime(&ctx, &sid);
                        child_pid_to_kill = cpid;
                        gw_tx_to_cancel = gtx;
                        if let Some(entry) = meta.sessions.get_mut(&sid) {
                            entry.phase = SessionPhase::Aborted;
                            entry.started_work_at_ms = None;
                            entry.busy_step = None;
                            entry.queued_prompts.clear();
                        }
                        cleanup_session_dialogs_and_elicitations(&ctx, &mut meta, &id, now);
                        let _ = TriageDag::settle_on_blocker_failed_or_aborted(&mut meta, &sid, now);
                        force_aborted = true;
                    }
                    let target_provider_slug = target_model.provider_slug().to_string();
                    let target_has_reasoning = target_model.has_reasoning()
                        && !is_non_reasoning_orchestrator_id(&model_id);
                    let entry = meta.sessions.get_mut(&sid).unwrap();
                    entry.model_id = model_id;
                    entry.model_name = target_model.name;
                    entry.provider = target_model.provider;
                    entry.provider_slug = Some(target_provider_slug);
                    if target_has_reasoning {
                        entry.desired_effort = desired_effort;
                        entry.effective_effort = effective_effort;
                    }
                    entry.queued_switch = None;
                }
            }
        }

        {
            let entry = meta.sessions.get_mut(&sid).unwrap();
            entry.model_locked_by = next_lock;
            if let Some(mode) = req.mode {
                entry.mode = mode;
            }
            entry.rev = entry.rev.saturating_add(1);
            entry.updated_at_ms = now;
        }

        let summary = meta.sessions[&sid].to_summary_lite(&meta.toast_engine);
        let model_has_reasoning = !is_non_reasoning_orchestrator_id(&summary.model_id)
            && meta
                .find_model(&format!(
                    "{}/{}",
                    summary.effective_provider_slug(),
                    summary.model_id
                ))
                .or_else(|| meta.find_model(&summary.model_id))
                .is_some_and(|m| m.has_reasoning());
        meta.mark_dirty(true);
        meta.emit(HubPayload::SessionUpsert {
            session: summary.clone(),
        });
        meta.idle_notify.notify_waiters();
        let persisted = meta.to_persisted_meta_file();
        (
            summary,
            model_has_reasoning,
            push_model_and_effort,
            force_aborted,
            child_pid_to_kill,
            gw_tx_to_cancel,
            persisted,
        )
    };

    let (
        summary,
        model_has_reasoning,
        push_model_and_effort,
        force_aborted,
        child_pid,
        gw_cancel_tx,
        persisted,
    ) = result;
    if let Some(pid) = child_pid {
        kill_process_group(pid);
    }
    if let Some(tx) = gw_cancel_tx {
        let _ = tx.send(true);
    }
    if force_aborted {
        let mgr = ctx.acp_manager();
        let sid_c = id.clone();
        tokio::spawn(async move {
            mgr.cancel_or_steer(&sid_c).await;
        });
    }
    ctx.persist_meta_snapshot(&persisted);

    let mgr = ctx.acp_manager();
    if summary.provider == ProviderKind::AntigravityAcp && mgr.handle(&id).is_some() {
        let sid_cfg = id;
        let mid = summary.model_id.clone();
        let eff = summary.effective_effort;
        let req_mode = req.mode;
        tokio::spawn(async move {
            if push_model_and_effort {
                let _ = mgr.set_config_option(&sid_cfg, "model", &mid).await;
                if model_has_reasoning {
                    let _ = mgr
                        .set_config_option(&sid_cfg, "thought_level", eff.as_str())
                        .await;
                }
            }
            if let Some(mode) = req_mode {
                let _ = mgr
                    .set_config_option(&sid_cfg, "mode", mode.as_str())
                    .await;
            }
        });
    }
    (StatusCode::OK, Json(summary)).into_response()
}

fn decode_percent(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (
                (bytes[i + 1] as char).to_digit(16),
                (bytes[i + 2] as char).to_digit(16),
            )
        {
            out.push(((hi << 4) | lo) as u8);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

pub(crate) async fn pin_model(
    State(ctx): State<AppContext>,
    AxumPath(raw_model_id): AxumPath<String>,
) -> Response {
    let model_id = decode_percent(raw_model_id.trim_start_matches('/'));
    if model_id.trim().is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": "model_id must not be empty" })),
        )
            .into_response();
    }
    let (pins, changed) = {
        let mut meta = ctx.meta_store.write();
        let changed = if !meta.pinned_model_ids.iter().any(|p| p == &model_id) {
            meta.pinned_model_ids.push(model_id);
            let models = meta.models.clone();
            let pins = meta.pinned_model_ids.clone();
            meta.emit(HubPayload::CatalogUpdated {
                models,
                pinned_model_ids: pins,
            });
            true
        } else {
            false
        };
        (meta.pinned_model_ids.clone(), changed)
    };
    if changed {
        ctx.persist_pinned_models_snapshot(&pins);
    }
    (StatusCode::OK, Json(serde_json::json!({ "pinned_model_ids": pins }))).into_response()
}

pub(crate) async fn unpin_model(
    State(ctx): State<AppContext>,
    AxumPath(raw_model_id): AxumPath<String>,
) -> Response {
    let model_id = decode_percent(raw_model_id.trim_start_matches('/'));
    let (pins, changed) = {
        let mut meta = ctx.meta_store.write();
        let prev = meta.pinned_model_ids.len();
        meta.pinned_model_ids.retain(|p| p != &model_id);
        let changed = meta.pinned_model_ids.len() != prev;
        if changed {
            let models = meta.models.clone();
            let pins = meta.pinned_model_ids.clone();
            meta.emit(HubPayload::CatalogUpdated {
                models,
                pinned_model_ids: pins,
            });
        }
        (meta.pinned_model_ids.clone(), changed)
    };
    if changed {
        ctx.persist_pinned_models_snapshot(&pins);
    }
    (StatusCode::OK, Json(serde_json::json!({ "pinned_model_ids": pins }))).into_response()
}

pub(crate) async fn btw_action(
    State(ctx): State<AppContext>,
    AxumPath(id): AxumPath<String>,
    Json(req): Json<BtwActionRequest>,
) -> Response {
    let sid = SessionId::from(id.as_str());
    let now = now_ms();

    if let BtwActionRequest::PromoteTab { ref tab_id } = req {
        let child_id = {
            let mut meta = ctx.meta_store.write();
            let Some(entry) = meta.sessions.get(&sid) else {
                return StatusCode::NOT_FOUND.into_response();
            };
            if !entry.btw_tabs.iter().any(|t| &t.id == tab_id) {
                return StatusCode::NOT_FOUND.into_response();
            }
            SessionId::from(meta.alloc_id("sess"))
        };
        let child_t_arc = match ctx.transcript_store.get_or_load(&child_id).await {
            Ok(a) => a,
            Err(e) => {
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(serde_json::json!({ "error": e.to_string() })),
                )
                    .into_response();
            }
        };
        let mut child_t_guard = child_t_arc.lock().await;
        let promote_res = (|| {
            let mut meta = ctx.meta_store.write();
            let extracted = {
                match meta.sessions.get_mut(&sid) {
                    None => None,
                    Some(entry) => match entry.btw_tabs.iter().position(|t| &t.id == tab_id) {
                        None => None,
                        Some(pos) => {
                            let tab = entry.btw_tabs.remove(pos);
                            if entry.active_btw_tab.as_deref() == Some(tab_id.as_str()) {
                                entry.active_btw_tab = entry.btw_tabs.last().map(|t| t.id.clone());
                            }
                            entry.rev = entry.rev.saturating_add(1);
                            Some((
                                entry.cwd.clone(),
                                entry.repo_group.clone(),
                                entry.model_id.clone(),
                                entry.model_name.clone(),
                                entry.provider,
                                tab.messages,
                            ))
                        }
                    },
                }
            };
            let (parent_cwd, parent_repo, model_id, model_name, provider, tab_msgs) = extracted?;
            let slot_number = meta.alloc_first_free_slot();
            let title = tab_msgs
                .first()
                .map(|m| m.text.chars().take(48).collect())
                .unwrap_or_else(|| "Promoted /btw".into());
            let last_preview = tab_msgs
                .iter()
                .rev()
                .find(|m| !m.text.is_empty())
                .map(|m| m.text.clone());
            let child_entry = SessionMetaEntry {
                id: child_id.clone(),
                rev: 1,
                title,
                repo_group: parent_repo,
                cwd: parent_cwd,
                parent_id: Some(sid.clone()),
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
                message_count: tab_msgs.len(),
                touched: true,
                model_id,
                model_name: model_name.clone(),
                desired_effort: EffortLevel::Medium,
                effective_effort: EffortLevel::Medium,
                mode: PermissionMode::Default,
                last_message_preview: last_preview,
                provider,
                btw_tabs: vec![BtwTab {
                    id: "btw-1".into(),
                    index: 1,
                    model_name,
                    messages: Vec::new(),
                    working: false,
                    queued_prompts: Vec::new(),
                }],
                active_btw_tab: Some("btw-1".into()),
                ..Default::default()
            };
            let child_summary = child_entry.to_summary_lite(&meta.toast_engine);
            meta.insert_session(child_entry);
            meta.emit(HubPayload::SessionUpsert {
                session: child_summary.clone(),
            });
            let parent_entry = &meta.sessions[&sid];
            let tabs = parent_entry.btw_tabs.clone();
            let active_tab = parent_entry.active_btw_tab.clone();
            meta.emit(HubPayload::BtwUpdated {
                session_id: id,
                tabs: tabs.clone(),
                active_tab: active_tab.clone(),
            });
            meta.mark_dirty(true);
            let persisted = meta.to_persisted_meta_file();
            Some((
                BtwActionResponse {
                    tabs,
                    active_tab,
                    promoted_session: Some(child_summary),
                    summary_text: None,
                },
                tab_msgs,
                persisted,
            ))
        })();
        let Some((resp_obj, tab_msgs, persisted)) = promote_res else {
            drop(child_t_guard);
            let _ = ctx.transcript_store.remove_session_transcript(&child_id).await;
            return StatusCode::NOT_FOUND.into_response();
        };
        for m in &tab_msgs {
            child_t_guard.fold_message(m.clone());
        }
        drop(child_t_guard);
        if !tab_msgs.is_empty() {
            let _ = ctx
                .transcript_store
                .append_messages(&child_id, &tab_msgs)
                .await;
        }
        ctx.persist_meta_snapshot(&persisted);
        return (StatusCode::OK, Json(resp_obj)).into_response();
    }

    if let BtwActionRequest::Prompt {
        ref attachments, ..
    } = req
    {
        if attachments.len() > 4 {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({ "error": "too many attachments (max 4)" })),
            )
                .into_response();
        }
        let total_att_bytes: usize = attachments.iter().map(|a| a.base64_data.len()).sum();
        if total_att_bytes > 14_000_000 {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({ "error": "attachments exceed 14MB limit" })),
            )
                .into_response();
        }
    }

    let (resp_obj, persisted_opt) = {
        let mut meta = ctx.meta_store.write();
        if !meta.sessions.contains_key(&sid) {
            return StatusCode::NOT_FOUND.into_response();
        }
        let mut summary_text = None;
        let mut dirty = true;

        match req {
            BtwActionRequest::NewTab { model_id } => {
                let mname = model_id.as_deref().map(|mid| meta.resolve_model(mid).name);
                let idx = {
                    let mut rt_guard = ctx.session_runtime.lock().unwrap_or_else(|e| e.into_inner());
                    let rt = rt_guard.entry(sid.clone()).or_default();
                    let next = rt.next_btw_idx.max(2);
                    rt.next_btw_idx = next + 1;
                    next
                };
                let entry = meta.sessions.get_mut(&sid).unwrap();
                let tid = format!("btw-{idx}");
                entry.btw_tabs.push(BtwTab {
                    id: tid.clone(),
                    index: idx,
                    model_name: mname.unwrap_or_else(|| entry.model_name.clone()),
                    messages: Vec::new(),
                    working: false,
                    queued_prompts: Vec::new(),
                });
                entry.active_btw_tab = Some(tid);
                entry.rev = entry.rev.saturating_add(1);
            }
            BtwActionRequest::CloseTab { tab_id } => {
                let entry = meta.sessions.get_mut(&sid).unwrap();
                entry.btw_tabs.retain(|t| t.id != tab_id);
                if entry.active_btw_tab.as_deref() == Some(tab_id.as_str()) {
                    entry.active_btw_tab = entry.btw_tabs.last().map(|t| t.id.clone());
                }
                entry.rev = entry.rev.saturating_add(1);
            }
            BtwActionRequest::SelectTab { tab_id } => {
                let entry = meta.sessions.get_mut(&sid).unwrap();
                if !entry.btw_tabs.iter().any(|t| t.id == tab_id) {
                    return StatusCode::NOT_FOUND.into_response();
                }
                entry.active_btw_tab = Some(tab_id);
                entry.rev = entry.rev.saturating_add(1);
            }
            BtwActionRequest::ClearTab { tab_id } => {
                let entry = meta.sessions.get_mut(&sid).unwrap();
                if let Some(t) = entry.btw_tabs.iter_mut().find(|t| t.id == tab_id) {
                    t.messages.clear();
                }
                entry.rev = entry.rev.saturating_add(1);
            }
            BtwActionRequest::SummarizeTab { tab_id } => {
                dirty = false;
                let entry = &meta.sessions[&sid];
                let Some(t) = entry.btw_tabs.iter().find(|t| t.id == tab_id) else {
                    return StatusCode::NOT_FOUND.into_response();
                };
                summary_text = Some(
                    t.messages
                        .iter()
                        .map(|m| m.text.as_str())
                        .collect::<Vec<_>>()
                        .join(" | "),
                );
            }
            BtwActionRequest::AbortTab { tab_id } => {
                let entry = meta.sessions.get_mut(&sid).unwrap();
                let Some(t) = entry.btw_tabs.iter_mut().find(|t| t.id == tab_id) else {
                    return StatusCode::NOT_FOUND.into_response();
                };
                t.working = false;
                t.queued_prompts.clear();
                entry.rev = entry.rev.saturating_add(1);
            }
            BtwActionRequest::Prompt {
                tab_id,
                text,
                attachments,
            } => {
                let msg_id = meta.alloc_id("bmsg");
                let reply_id = meta.alloc_id("bmsg");
                let (_, display_text) = format_prompt_display_text(&text, &attachments);
                let entry = meta.sessions.get_mut(&sid).unwrap();
                let Some(tab) = entry.btw_tabs.iter_mut().find(|t| t.id == tab_id) else {
                    return StatusCode::NOT_FOUND.into_response();
                };
                tab.messages.push(ChatMessage {
                    id: msg_id,
                    role: MessageRole::User,
                    text: display_text.clone(),
                    thought: None,
                    created_at_ms: now,
                    tool_calls: Vec::new(),
                    is_recovered: false,
                });
                tab.messages.push(ChatMessage {
                    id: reply_id,
                    role: MessageRole::Assistant,
                    text: format!("[/btw] {display_text}"),
                    thought: None,
                    created_at_ms: now,
                    tool_calls: Vec::new(),
                    is_recovered: false,
                });
                entry.active_btw_tab = Some(tab_id);
                entry.rev = entry.rev.saturating_add(1);
                entry.updated_at_ms = now;
            }
            BtwActionRequest::PromoteTab { .. } => unreachable!(),
        }

        let entry = &meta.sessions[&sid];
        let tabs = entry.btw_tabs.clone();
        let active_tab = entry.active_btw_tab.clone();
        meta.emit(HubPayload::BtwUpdated {
            session_id: id,
            tabs: tabs.clone(),
            active_tab: active_tab.clone(),
        });
        let persisted = if dirty {
            meta.mark_dirty(true);
            Some(meta.to_persisted_meta_file())
        } else {
            None
        };
        (
            BtwActionResponse {
                tabs,
                active_tab,
                promoted_session: None,
                summary_text,
            },
            persisted,
        )
    };
    if let Some(p) = persisted_opt {
        ctx.persist_meta_snapshot(&p);
    }
    (StatusCode::OK, Json(resp_obj)).into_response()
}

#[derive(Deserialize)]
pub(crate) struct FoldersQuery {
    q: Option<String>,
    cwd: Option<String>,
}

pub(crate) async fn get_folders(
    State(ctx): State<AppContext>,
    Query(query): Query<FoldersQuery>,
) -> Json<Vec<FolderCandidateDto>> {
    let (sessions, fallback_cwd) = {
        let meta = ctx.meta_store.read();
        let sessions = meta.all_summaries_lite();
        let fallback_cwd = sessions
            .iter()
            .find(|s| !s.lifecycle.is_archived())
            .map(|s| s.cwd.clone())
            .unwrap_or_default();
        (sessions, fallback_cwd)
    };
    let current_cwd = query.cwd.unwrap_or(fallback_cwd);
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let candidates = discover_project_folders(&current_cwd, &sessions, home.as_deref());
    let filtered = match query.q.as_deref() {
        Some(q) if !q.trim().is_empty() => {
            filter_and_augment_folders(&candidates, q, &current_cwd, home.as_deref())
        }
        _ => candidates,
    };
    Json(filtered)
}

pub(crate) async fn resolve_launch_cwd_handler(
    State(ctx): State<AppContext>,
    Json(req): Json<ResolveLaunchCwdRequest>,
) -> Json<agy_protocol::wire::LaunchCwdAction> {
    let sessions = ctx.meta_store.read().all_summaries_lite();
    let home = std::env::var_os("HOME").map(PathBuf::from);
    Json(resolve_launch_cwd(&req.cwd, home.as_deref(), None, &sessions))
}

pub(crate) async fn reply_dialog(
    State(ctx): State<AppContext>,
    AxumPath(request_id): AxumPath<String>,
    Json(req): Json<DialogReplyRequest>,
) -> Response {
    let (outcome, waiter_opt, inbox_opt) = {
        let mut meta = ctx.meta_store.write();
        if meta
            .toast_engine
            .pending_dialogs()
            .iter()
            .any(|d| d.request_id == request_id)
            && !meta.toast_engine.dialog_has_option(&request_id, &req.choice)
        {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({ "error": "invalid dialog option" })),
            )
                .into_response();
        }
        let dlg_sid = meta
            .toast_engine
            .pending_dialogs()
            .into_iter()
            .find(|d| d.request_id == request_id)
            .map(|d| d.session_id);
        let (outcome, toast_ev) = meta
            .toast_engine
            .resolve_dialog(&request_id, &req.choice, now_ms());
        match outcome {
            agy_protocol::session::CasOutcome::Applied => {
                if let Some(ev) = toast_ev {
                    meta.emit(HubPayload::Toast { event: ev });
                }
                let waiter = ctx
                    .dialog_waiters
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .remove(&request_id);
                meta.emit(HubPayload::DialogResolved {
                    request_id,
                    choice: req.choice.clone(),
                });
                if let Some(sid) = dlg_sid {
                    maybe_resume_working(&mut meta, &sid);
                }
                meta.idle_notify.notify_waiters();
                (outcome, waiter, Some(meta.toast_engine.inbox()))
            }
            other => (other, None, None),
        }
    };

    match outcome {
        agy_protocol::session::CasOutcome::Applied => {
            if let Some(tx) = waiter_opt {
                let _ = tx.send(req.choice);
            }
            if let Some(inb) = inbox_opt {
                ctx.persist_inbox_snapshot(&inb);
            }
            (
                StatusCode::OK,
                Json(serde_json::json!({ "outcome": "applied" })),
            )
                .into_response()
        }
        agy_protocol::session::CasOutcome::Conflict => (
            StatusCode::CONFLICT,
            Json(serde_json::json!({ "outcome": "conflict" })),
        )
            .into_response(),
        agy_protocol::session::CasOutcome::Gone => (
            StatusCode::GONE,
            Json(serde_json::json!({ "outcome": "gone" })),
        )
            .into_response(),
    }
}

pub(crate) async fn reply_elicitation(
    State(ctx): State<AppContext>,
    AxumPath(request_id): AxumPath<String>,
    Json(req): Json<ElicitationReplyRequest>,
) -> Response {
    let (outcome, waiter_opt, inbox_opt) = {
        let mut meta = ctx.meta_store.write();
        let elic_sid = meta
            .toast_engine
            .pending_elicitations()
            .into_iter()
            .find(|e| e.request_id == request_id)
            .map(|e| e.session_id);
        if elic_sid.is_some()
            && let Err(msg) = meta.toast_engine.validate_elicitation_reply(&request_id, &req)
        {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({ "error": msg })),
            )
                .into_response();
        }
        let (outcome, toast_ev) = meta
            .toast_engine
            .resolve_elicitation(&request_id, &req, now_ms());
        if let Some(ev) = toast_ev {
            meta.emit(HubPayload::Toast { event: ev });
        }
        match outcome {
            agy_protocol::session::CasOutcome::Applied => {
                let waiter = ctx
                    .elicitation_waiters
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .remove(&request_id);
                meta.emit(HubPayload::ElicitationResolved {
                    request_id,
                    action: req.action,
                });
                if let Some(sid) = elic_sid {
                    maybe_resume_working(&mut meta, &sid);
                }
                meta.idle_notify.notify_waiters();
                (outcome, waiter, Some(meta.toast_engine.inbox()))
            }
            other => (other, None, None),
        }
    };

    match outcome {
        agy_protocol::session::CasOutcome::Applied => {
            if let Some(tx) = waiter_opt {
                let _ = tx.send(req);
            }
            if let Some(inb) = inbox_opt {
                ctx.persist_inbox_snapshot(&inb);
            }
            (
                StatusCode::OK,
                Json(serde_json::json!({ "outcome": "applied" })),
            )
                .into_response()
        }
        agy_protocol::session::CasOutcome::Conflict => (
            StatusCode::CONFLICT,
            Json(serde_json::json!({ "outcome": "conflict" })),
        )
            .into_response(),
        agy_protocol::session::CasOutcome::Gone => (
            StatusCode::GONE,
            Json(serde_json::json!({ "outcome": "gone" })),
        )
            .into_response(),
    }
}

pub(crate) async fn toast_action(
    State(ctx): State<AppContext>,
    AxumPath(toast_id): AxumPath<String>,
    Json(req): Json<ActionReplyRequest>,
) -> Response {
    let now = now_ms();
    enum SidePost {
        Dialog {
            tx: Option<oneshot::Sender<String>>,
            choice: String,
        },
        Elicit {
            tx: Option<oneshot::Sender<ElicitationReplyRequest>>,
            action: ElicitationReplyAction,
        },
        None,
    }

    let (outcome, post, persisted_opt, cfg_opt, inbox_opt) = {
        let mut meta = ctx.meta_store.write();
        let (outcome, toast_ev, side_effect) = meta.toast_engine.resolve_toast_action(
            &toast_id,
            &req.action_id,
            req.undo_token.as_deref(),
            now,
        );
        let has_toast_ev = toast_ev.is_some();
        if let Some(ev) = toast_ev {
            meta.emit(HubPayload::Toast { event: ev });
        }
        match outcome {
            agy_protocol::session::CasOutcome::Applied => {
                let mut persisted_opt = None;
                let mut cfg_opt = None;
                let post = match side_effect {
                    Some(ToastSideEffect::UndoArchive { session_id }) => {
                        let sid = SessionId::from(session_id.as_str());
                        if meta.unarchive_session(&sid, now).is_some() {
                            let prev_len = meta.runtime_config.session_mux.archived_sessions.len();
                            meta.runtime_config
                                .session_mux
                                .archived_sessions
                                .retain(|s| s != &session_id);
                            if meta.runtime_config.session_mux.archived_sessions.len() != prev_len {
                                cfg_opt = Some(meta.runtime_config.clone());
                            }
                            persisted_opt = Some(meta.to_persisted_meta_file());
                        }
                        SidePost::None
                    }
                    Some(ToastSideEffect::DialogReply { request_id, choice }) => {
                        let sid = meta
                            .toast_engine
                            .inbox()
                            .into_iter()
                            .find(|t| t.id == toast_id)
                            .and_then(|t| t.session_id);
                        let tx = ctx
                            .dialog_waiters
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .remove(&request_id);
                        meta.emit(HubPayload::DialogResolved {
                            request_id,
                            choice: choice.clone(),
                        });
                        if let Some(s) = sid {
                            maybe_resume_working(&mut meta, &s);
                        }
                        SidePost::Dialog { tx, choice }
                    }
                    Some(ToastSideEffect::ElicitationReply { request_id, action }) => {
                        let sid = meta
                            .toast_engine
                            .inbox()
                            .into_iter()
                            .find(|t| t.id == toast_id)
                            .and_then(|t| t.session_id);
                        let tx = ctx
                            .elicitation_waiters
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .remove(&request_id);
                        meta.emit(HubPayload::ElicitationResolved { request_id, action });
                        if let Some(s) = sid {
                            maybe_resume_working(&mut meta, &s);
                        }
                        SidePost::Elicit { tx, action }
                    }
                    None => SidePost::None,
                };
                meta.idle_notify.notify_waiters();
                let inbox_opt = has_toast_ev.then(|| meta.toast_engine.inbox());
                (outcome, post, persisted_opt, cfg_opt, inbox_opt)
            }
            other => (
                other,
                SidePost::None,
                None,
                None,
                has_toast_ev.then(|| meta.toast_engine.inbox()),
            ),
        }
    };

    if let Some(inb) = inbox_opt {
        ctx.persist_inbox_snapshot(&inb);
    }
    if let Some(p) = persisted_opt {
        ctx.persist_meta_snapshot(&p);
    }
    if cfg_opt.is_some() {
        ctx.persist_latest_runtime_config();
    }
    match post {
        SidePost::Dialog { tx: Some(tx), choice } => {
            let _ = tx.send(choice);
        }
        SidePost::Elicit {
            tx: Some(tx),
            action,
        } => {
            let _ = tx.send(ElicitationReplyRequest {
                action,
                values: BTreeMap::new(),
            });
        }
        _ => {}
    }

    match outcome {
        agy_protocol::session::CasOutcome::Applied => (
            StatusCode::OK,
            Json(serde_json::json!({ "outcome": "applied" })),
        )
            .into_response(),
        agy_protocol::session::CasOutcome::Conflict => (
            StatusCode::CONFLICT,
            Json(serde_json::json!({ "outcome": "conflict" })),
        )
            .into_response(),
        agy_protocol::session::CasOutcome::Gone => (
            StatusCode::GONE,
            Json(serde_json::json!({ "outcome": "gone" })),
        )
            .into_response(),
    }
}

pub(crate) async fn patch_triage_operator(
    State(ctx): State<AppContext>,
    AxumPath(id): AxumPath<String>,
    Json(req): Json<PatchTriageRequest>,
) -> Response {
    patch_triage_inner(ctx, id, req, TriageActor::ManualTui).await
}

pub(crate) async fn patch_triage_remote(
    State(ctx): State<AppContext>,
    AxumPath(id): AxumPath<String>,
    Json(req): Json<PatchTriageRequest>,
) -> Response {
    patch_triage_inner(ctx, id, req, TriageActor::RemoteClient).await
}

pub(crate) async fn patch_triage_agent(
    State(ctx): State<AppContext>,
    Extension(claims): Extension<PeerTokenClaims>,
    AxumPath(id): AxumPath<String>,
    Json(req): Json<PatchTriageRequest>,
) -> Response {
    if claims.scope != crate::domain::auth::PeerScope::OrganizerTriage {
        return (
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({ "error": "organizer_triage scope required" })),
        )
            .into_response();
    }
    if claims.sid.as_str().starts_with("sess-") {
        let has_cap = ctx
            .meta_store
            .read()
            .sessions
            .get(&claims.sid)
            .is_some_and(|entry| entry.lifecycle.is_active() && entry.organizer_triage);
        if !has_cap {
            return (
                StatusCode::FORBIDDEN,
                Json(serde_json::json!({ "error": "organizer_triage capability revoked" })),
            )
                .into_response();
        }
    }
    patch_triage_inner(
        ctx,
        id,
        req,
        TriageActor::OrganizerAgent {
            caller_session_id: claims.sid,
        },
    )
    .await
}

async fn patch_triage_inner(
    ctx: AppContext,
    id: String,
    req: PatchTriageRequest,
    actor: TriageActor,
) -> Response {
    let now = now_ms();
    let res = {
        let mut meta = ctx.meta_store.write();
        let Some(sid) = meta.resolve_session_id(&id) else {
            return (
                StatusCode::NOT_FOUND,
                Json(serde_json::json!({ "error": "not found" })),
            )
                .into_response();
        };
        match TriageDag::apply_triage_patch(&mut meta, &sid, &req, actor, now) {
            Ok(summary) => {
                let persisted = meta.to_persisted_meta_file();
                Ok((summary, persisted))
            }
            Err(err) => Err(err),
        }
    };

    match res {
        Ok((summary, persisted)) => {
            ctx.persist_meta_snapshot(&persisted);
            (StatusCode::OK, Json(summary)).into_response()
        }
        Err(TriagePatchError::NotFound) => (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": "not found" })),
        )
            .into_response(),
        Err(TriagePatchError::Conflict { latest }) => {
            (StatusCode::CONFLICT, Json(*latest)).into_response()
        }
        Err(TriagePatchError::Unprocessable(msg)) => (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(serde_json::json!({ "error": msg })),
        )
            .into_response(),
    }
}

#[derive(Deserialize)]
pub(crate) struct PeersQuery {
    #[serde(default)]
    include_self: bool,
    cluster: Option<String>,
    bucket: Option<TriageBucket>,
    limit: Option<usize>,
}

fn entry_to_peer_list_view(
    entry: &SessionMetaEntry,
    summary: &SessionSummaryLite,
    caller_sid: Option<&SessionId>,
) -> PeerSessionView {
    PeerSessionView {
        id: entry.id.clone(),
        acp_session_id: entry.acp_session_id.clone(),
        is_self: caller_sid.is_some_and(|c| c == &entry.id),
        title: entry.title.clone(),
        repo_group: entry.repo_group.clone(),
        cwd: entry.cwd.clone(),
        phase: entry.phase,
        bucket: summary.bucket,
        triage_rev: entry.triage.rev,
        parked: entry.lifecycle.is_parked(),
        cluster: entry.triage.cluster.clone(),
        waiting_on: entry.triage.waiting_on.clone(),
        git_branch: entry.git.branch.clone(),
        dirty_files: Vec::new(),
        margin_goal: entry.margin_preview.goal.clone(),
        margin_stance: entry.margin_preview.stance.clone(),
        margin_take_why: None,
        margin_steps: Vec::new(),
        margin_outcome: entry.margin_preview.outcome_label.clone(),
        updated_at_ms: entry.updated_at_ms,
    }
}

pub(crate) async fn get_peers_operator(
    State(ctx): State<AppContext>,
    Query(query): Query<PeersQuery>,
) -> Json<Vec<PeerSessionView>> {
    Json(list_peers_inner(&ctx, query, None))
}

pub(crate) async fn get_peers_agent(
    State(ctx): State<AppContext>,
    Extension(claims): Extension<PeerTokenClaims>,
    Query(query): Query<PeersQuery>,
) -> Json<Vec<PeerSessionView>> {
    Json(list_peers_inner(&ctx, query, Some(&claims.sid)))
}

fn list_peers_inner(
    ctx: &AppContext,
    query: PeersQuery,
    caller_sid: Option<&SessionId>,
) -> Vec<PeerSessionView> {
    let limit = query.limit.unwrap_or(20).clamp(1, 50);
    let cluster_filter = query
        .cluster
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let meta = ctx.meta_store.read();
    let mut out: Vec<PeerSessionView> = meta
        .sessions
        .values()
        .filter(|entry| entry.lifecycle.is_active())
        .filter(|entry| {
            if query.include_self {
                true
            } else {
                caller_sid.is_none_or(|c| c != &entry.id)
            }
        })
        .filter(|entry| {
            cluster_filter.is_none_or(|c| entry.triage.cluster.as_deref() == Some(c))
        })
        .filter_map(|entry| {
            let summary = entry.to_summary_lite(&meta.toast_engine);
            if query.bucket.is_some_and(|b| summary.bucket != Some(b)) {
                return None;
            }
            Some(entry_to_peer_list_view(entry, &summary, caller_sid))
        })
        .collect();
    out.sort_by(|a, b| {
        b.updated_at_ms
            .cmp(&a.updated_at_ms)
            .then_with(|| a.id.cmp(&b.id))
    });
    out.truncate(limit);
    out
}

pub(crate) async fn get_peer_detail_operator(
    State(ctx): State<AppContext>,
    AxumPath(id): AxumPath<String>,
) -> Response {
    get_peer_detail_inner(ctx, id, None).await
}

pub(crate) async fn get_peer_detail_agent(
    State(ctx): State<AppContext>,
    Extension(claims): Extension<PeerTokenClaims>,
    AxumPath(id): AxumPath<String>,
) -> Response {
    get_peer_detail_inner(ctx, id, Some(claims.sid)).await
}

async fn read_git_dirty_files(cwd: &str) -> Vec<String> {
    let path = Path::new(cwd);
    if !path.is_dir() {
        return Vec::new();
    }
    let mut cmd = tokio::process::Command::new("git");
    cmd.current_dir(path)
        .args(["status", "--porcelain"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    configure_child_safety(&mut cmd);
    let Ok(Ok(out)) = tokio::time::timeout(Duration::from_secs(1), cmd.output()).await else {
        return Vec::new();
    };
    if !out.status.success() {
        return Vec::new();
    }
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|l| l.len() > 3)
        .map(|l| l[3..].trim().to_string())
        .take(50)
        .collect()
}

async fn get_peer_detail_inner(
    ctx: AppContext,
    id: String,
    caller_sid: Option<SessionId>,
) -> Response {
    let snapshot = {
        let meta = ctx.meta_store.read();
        let Some(sid) = meta.resolve_session_id(&id) else {
            return (
                StatusCode::NOT_FOUND,
                Json(serde_json::json!({ "error": "not found" })),
            )
                .into_response();
        };
        let entry = &meta.sessions[&sid];
        let summary = entry.to_summary_lite(&meta.toast_engine);
        (entry.clone(), summary)
    };
    let (entry, summary) = snapshot;
    let full_margin = ctx.load_margin_for_session(entry.acp_session_id.as_deref());
    let dirty_files = read_git_dirty_files(&entry.cwd).await;
    let preview = full_margin.to_preview();

    let view = PeerSessionView {
        id: entry.id.clone(),
        acp_session_id: entry.acp_session_id.clone(),
        is_self: caller_sid.as_ref().is_some_and(|c| c == &entry.id),
        title: entry.title,
        repo_group: entry.repo_group,
        cwd: entry.cwd,
        phase: entry.phase,
        bucket: summary.bucket,
        triage_rev: entry.triage.rev,
        parked: entry.lifecycle.is_parked(),
        cluster: entry.triage.cluster,
        waiting_on: entry.triage.waiting_on,
        git_branch: entry.git.branch,
        dirty_files,
        margin_goal: preview.goal.or(entry.margin_preview.goal),
        margin_stance: preview.stance.or(entry.margin_preview.stance),
        margin_take_why: full_margin.take.and_then(|t| t.why),
        margin_steps: full_margin.steps,
        margin_outcome: preview.outcome_label.or(entry.margin_preview.outcome_label),
        updated_at_ms: entry.updated_at_ms,
    };
    (StatusCode::OK, Json(view)).into_response()
}

pub(crate) async fn set_capabilities(
    State(ctx): State<AppContext>,
    AxumPath(id): AxumPath<String>,
    Json(req): Json<SetCapabilitiesRequest>,
) -> Response {
    let sid = SessionId::from(id.as_str());
    let now = now_ms();
    let (summary, persisted, changed_cap) = {
        let mut meta = ctx.meta_store.write();
        let changed = {
            let Some(entry) = meta.sessions.get_mut(&sid) else {
                return (
                    StatusCode::NOT_FOUND,
                    Json(serde_json::json!({ "error": "not found" })),
                )
                    .into_response();
            };
            let changed = entry.organizer_triage != req.organizer_triage;
            entry.organizer_triage = req.organizer_triage;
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
    ctx.persist_meta_snapshot(&persisted);
    if changed_cap {
        let mgr = ctx.acp_manager();
        tokio::spawn(async move {
            mgr.close_idle_session(&id).await;
        });
    }
    (StatusCode::OK, Json(summary)).into_response()
}

pub(crate) async fn get_config(State(ctx): State<AppContext>) -> Json<PiAgyConfig> {
    Json(ctx.meta_store.read().runtime_config.clone())
}

pub(crate) async fn update_config(
    State(ctx): State<AppContext>,
    Json(mut cfg): Json<PiAgyConfig>,
) -> Response {
    if let Err(msg) =
        crate::providers::gemini_web::validate_server_url(&cfg.gemini_web.effective_server_url())
    {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": msg })),
        )
            .into_response();
    }
    cfg.auto_compact.threshold_tokens = cfg
        .auto_compact
        .threshold_tokens
        .clamp(AUTO_COMPACT_MIN_TOKENS, AUTO_COMPACT_MAX_TOKENS);
    let saved = match save_pi_agy_config_to_path(&ctx.cfg_path, &cfg) {
        Ok(s) => s,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": e.to_string() })),
            )
                .into_response();
        }
    };
    ctx.disk_cache.invalidate_all();
    let (catalog_changed, _) = ctx.reload_disk_slices_into_meta();
    let mut meta = ctx.meta_store.write();
    meta.runtime_config = saved.clone();
    if catalog_changed {
        let (ms, pins) = (meta.models.clone(), meta.pinned_model_ids.clone());
        meta.emit(HubPayload::CatalogUpdated {
            models: ms,
            pinned_model_ids: pins,
        });
    }
    meta.emit(HubPayload::ConfigUpdated {
        config: PublicRuntimeConfig::from(&saved),
    });
    (StatusCode::OK, Json(saved)).into_response()
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
struct WorkspacesFile {
    active_name: Option<String>,
    #[serde(default)]
    presets: BTreeMap<String, Vec<String>>,
}

pub(crate) async fn workspaces(
    State(ctx): State<AppContext>,
    Json(req): Json<WorkspaceActionRequest>,
) -> Response {
    let session_ids: Vec<String> = {
        let meta = ctx.meta_store.read();
        meta.sessions.keys().map(|s| s.0.clone()).collect()
    };
    let mut wf: WorkspacesFile = fs::read(&ctx.workspaces_path)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default();
    let message = match req {
        WorkspaceActionRequest::Save { name } => {
            let n = name.unwrap_or_else(|| "default".into());
            wf.presets.insert(n.clone(), session_ids);
            wf.active_name = Some(n.clone());
            if let Err(e) = crate::store::atomic_write_0600(
                &ctx.workspaces_path,
                &serde_json::to_vec(&wf).unwrap_or_default(),
            ) {
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(serde_json::json!({ "error": e.to_string() })),
                )
                    .into_response();
            }
            format!("saved {n}")
        }
        WorkspaceActionRequest::Restore { name } => {
            wf.active_name = name.or(wf.active_name);
            "restored".into()
        }
        WorkspaceActionRequest::Clear => {
            wf.presets.clear();
            wf.active_name = None;
            if let Err(e) = crate::store::atomic_write_0600(
                &ctx.workspaces_path,
                &serde_json::to_vec(&wf).unwrap_or_default(),
            ) {
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(serde_json::json!({ "error": e.to_string() })),
                )
                    .into_response();
            }
            "cleared".into()
        }
        WorkspaceActionRequest::Status => "status".into(),
    };
    let saved_sessions = wf
        .active_name
        .as_ref()
        .and_then(|n| wf.presets.get(n))
        .map(Vec::len)
        .unwrap_or(0);
    (
        StatusCode::OK,
        Json(WorkspaceActionResponse {
            saved_sessions,
            active_name: wf.active_name,
            message,
        }),
    )
        .into_response()
}

pub(crate) async fn agy_command(
    State(ctx): State<AppContext>,
    Json(req): Json<AgyCommandRequest>,
) -> Response {
    match req {
        AgyCommandRequest::GwReload => {
            let cfg = ctx.meta_store.read().runtime_config.gemini_web.clone();
            let message = match list_web_chats(&cfg).await {
                Ok(list) => {
                    let count = list.len();
                    let mut meta = ctx.meta_store.write();
                    meta.web_chats = list.clone();
                    meta.emit(HubPayload::WebChatsUpdated { web_chats: list });
                    format!("Reloaded {count} Gemini Web chats")
                }
                Err(e) => {
                    let cached_len = ctx.meta_store.read().web_chats.len();
                    format!("Gemini Web reload offline ({cached_len} cached): {e}")
                }
            };
            return (
                StatusCode::OK,
                Json(AgyCommandResponse {
                    message,
                    auth_methods: vec![],
                    saved_sessions: vec![],
                    loaded_session: None,
                }),
            )
                .into_response();
        }
        AgyCommandRequest::GwSave => {
            let bindings = ctx
                .chat_bindings
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            if let Err(e) = save_chat_bindings_0600(&ctx.state_dir, &bindings) {
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(serde_json::json!({ "error": e.to_string() })),
                )
                    .into_response();
            }
            return (
                StatusCode::OK,
                Json(AgyCommandResponse {
                    message: format!("Saved {} Gemini Web bindings", bindings.len()),
                    auth_methods: vec![],
                    saved_sessions: vec![],
                    loaded_session: None,
                }),
            )
                .into_response();
        }
        AgyCommandRequest::MemoryStatus => {
            let sess_count = ctx.meta_store.read().sessions.len();
            let bind_count = ctx
                .chat_bindings
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .len();
            return (
                StatusCode::OK,
                Json(AgyCommandResponse {
                    message: format!(
                        "Memory status: {sess_count} sessions, {bind_count} web bindings"
                    ),
                    auth_methods: vec![],
                    saved_sessions: vec![],
                    loaded_session: None,
                }),
            )
                .into_response();
        }
        AgyCommandRequest::MemorySync => {
            let sess_count = ctx.meta_store.read().sessions.len();
            let bindings = ctx
                .chat_bindings
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            let _ = save_chat_bindings_0600(&ctx.state_dir, &bindings);
            return (
                StatusCode::OK,
                Json(AgyCommandResponse {
                    message: format!("Memory synced ({sess_count} sessions)"),
                    auth_methods: vec![],
                    saved_sessions: vec![],
                    loaded_session: None,
                }),
            )
                .into_response();
        }
        AgyCommandRequest::RefreshQuota => {
            ctx.disk_cache.invalidate_quota();
            let refresh_ctx = ctx.clone();
            tokio::spawn(async move {
                let _ = refresh_ctx.refresh_quota_from_cli().await;
            });
            return (
                StatusCode::OK,
                Json(AgyCommandResponse {
                    message: "Refreshing usage quota...".to_string(),
                    auth_methods: vec![],
                    saved_sessions: vec![],
                    loaded_session: None,
                }),
            )
                .into_response();
        }
        AgyCommandRequest::RotatePeerKey => {
            return match ctx.peer_signer.rotate_key() {
                Ok(()) => {
                    let mgr = ctx.acp_manager();
                    tokio::spawn(async move {
                        mgr.close_all_idle().await;
                    });
                    (
                        StatusCode::OK,
                        Json(AgyCommandResponse {
                            message: "Rotated peer HMAC key".to_string(),
                            auth_methods: vec![],
                            saved_sessions: vec![],
                            loaded_session: None,
                        }),
                    )
                        .into_response()
                }
                Err(e) => (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(serde_json::json!({ "error": e.to_string() })),
                )
                    .into_response(),
            };
        }
        AgyCommandRequest::ReloadConfig => {
            ctx.disk_cache.invalidate_all();
            let (catalog_changed, config_changed) = ctx.reload_disk_slices_into_meta();
            {
                let mut meta = ctx.meta_store.write();
                if catalog_changed {
                    let (models, pinned_model_ids) =
                        (meta.models.clone(), meta.pinned_model_ids.clone());
                    meta.emit(HubPayload::CatalogUpdated {
                        models,
                        pinned_model_ids,
                    });
                }
                if config_changed {
                    let cfg = PublicRuntimeConfig::from(&meta.runtime_config);
                    meta.emit(HubPayload::ConfigUpdated { config: cfg });
                }
            }
            return (
                StatusCode::OK,
                Json(AgyCommandResponse {
                    message: "Reloaded hub config and catalog".to_string(),
                    auth_methods: vec![],
                    saved_sessions: vec![],
                    loaded_session: None,
                }),
            )
                .into_response();
        }
        AgyCommandRequest::LoadSavedSession {
            ref acp_session_id,
            ref cwd,
        } => {
            let trimmed_acp = acp_session_id.trim();
            if trimmed_acp.is_empty() {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(serde_json::json!({ "error": "acp_session_id must not be empty" })),
                )
                    .into_response();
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
                        return (
                            StatusCode::BAD_REQUEST,
                            Json(serde_json::json!({ "error": "cwd must be an existing directory" })),
                        )
                            .into_response();
                    }
                }
            };
            if let Some(existing_summary) = {
                let meta = ctx.meta_store.read();
                meta.resolve_session_id(trimmed_acp)
                    .and_then(|sid| meta.to_summary_lite(&sid))
            } {
                return (
                    StatusCode::OK,
                    Json(AgyCommandResponse {
                        message: format!("Loaded session {trimmed_acp}"),
                        saved_sessions: Vec::new(),
                        loaded_session: Some(existing_summary),
                        auth_methods: Vec::new(),
                    }),
                )
                    .into_response();
            }
            let sid = {
                let mut meta = ctx.meta_store.write();
                SessionId::from(meta.alloc_id("sess"))
            };
            let t_arc = match ctx.transcript_store.get_or_load(&sid).await {
                Ok(a) => a,
                Err(e) => {
                    return (
                        StatusCode::INTERNAL_SERVER_ERROR,
                        Json(serde_json::json!({ "error": e.to_string() })),
                    )
                        .into_response();
                }
            };
            let _t_guard = t_arc.lock().await;
            let final_cwd = canon_cwd.display().to_string();
            let (summary, persisted) = {
                let mut meta = ctx.meta_store.write();
                if let Some(existing_sid) = meta.resolve_session_id(trimmed_acp)
                    && let Some(existing_summary) = meta.to_summary_lite(&existing_sid)
                {
                    return (
                        StatusCode::OK,
                        Json(AgyCommandResponse {
                            message: format!("Loaded session {trimmed_acp}"),
                            saved_sessions: Vec::new(),
                            loaded_session: Some(existing_summary),
                            auth_methods: Vec::new(),
                        }),
                    )
                        .into_response();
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
            ctx.persist_meta_snapshot(&persisted);
            return (
                StatusCode::OK,
                Json(AgyCommandResponse {
                    message: format!("Loaded session {trimmed_acp}"),
                    saved_sessions: Vec::new(),
                    loaded_session: Some(summary),
                    auth_methods: Vec::new(),
                }),
            )
                .into_response();
        }
        _ => {}
    }

    match ctx.acp_manager().run_agy_command(&req).await {
        Ok(res) => (StatusCode::OK, Json(res)).into_response(),
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": e })),
        )
            .into_response(),
    }
}

pub(crate) async fn get_web_chats(State(ctx): State<AppContext>) -> Response {
    let cfg = ctx.meta_store.read().runtime_config.gemini_web.clone();
    match list_web_chats(&cfg).await {
        Ok(list) => {
            let mut meta = ctx.meta_store.write();
            meta.web_chats = list.clone();
            meta.emit(HubPayload::WebChatsUpdated {
                web_chats: list.clone(),
            });
            (StatusCode::OK, Json(list)).into_response()
        }
        Err(_) => {
            let list = ctx.meta_store.read().web_chats.clone();
            (StatusCode::OK, Json(list)).into_response()
        }
    }
}

pub(crate) async fn open_web_chat(
    State(ctx): State<AppContext>,
    Json(req): Json<OpenWebChatRequest>,
) -> Response {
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
                return (
                    StatusCode::BAD_REQUEST,
                    Json(serde_json::json!({ "error": "cwd must be an existing directory" })),
                )
                    .into_response();
            }
        }
    };
    let cfg = ctx.meta_store.read().runtime_config.gemini_web.clone();
    let (title, msgs) = fetch_web_chat_messages(&cfg, &req.cid)
        .await
        .unwrap_or_else(|_| (req.cid.clone(), Vec::new()));

    let existing_sid = {
        let bindings = ctx.chat_bindings.lock().unwrap_or_else(|e| e.into_inner());
        let found = bindings
            .iter()
            .find(|(_, b)| b.active_cid.as_deref() == Some(req.cid.as_str()))
            .map(|(k, _)| SessionId::from(k.as_str()));
        drop(bindings);
        found.filter(|sid| ctx.meta_store.read().sessions.contains_key(sid))
    };

    let target_sid = match existing_sid {
        Some(sid) => sid,
        None => {
            let mut meta = ctx.meta_store.write();
            SessionId::from(meta.alloc_id("sess"))
        }
    };

    let t_arc = match ctx.transcript_store.get_or_load(&target_sid).await {
        Ok(a) => a,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": e.to_string() })),
            )
                .into_response();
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
        let mut meta = ctx.meta_store.write();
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
                }],
                active_btw_tab: Some("btw-1".into()),
                ..Default::default()
            };
            let s = entry.to_summary_lite(&meta.toast_engine);
            meta.insert_session(entry);
            meta.emit(HubPayload::SessionUpsert { session: s.clone() });
            let mut bindings = ctx.chat_bindings.lock().unwrap_or_else(|e| e.into_inner());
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
            bindings_opt = Some(bindings.clone());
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
        let _ = ctx
            .transcript_store
            .append_messages(&target_sid, &new_msgs)
            .await;
    }
    if let Some(bindings) = bindings_opt {
        let _ = save_chat_bindings_0600(&ctx.state_dir, &bindings);
    }
    ctx.persist_meta_snapshot(&persisted);
    (StatusCode::OK, Json(summary)).into_response()
}
