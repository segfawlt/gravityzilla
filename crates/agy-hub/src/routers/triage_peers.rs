use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use agy_protocol::session::{ElicitationReplyRequest, SessionId, SessionSummaryLite};
use agy_protocol::triage::{TriageActor, TriageBucket};
use agy_protocol::wire::{
    ActionReplyRequest, DialogReplyRequest, PatchTriageRequest, PeerSessionView,
};
use axum::Json;
use axum::extract::{Extension, Path as AxumPath, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde::Deserialize;

use crate::AppContext;
use crate::domain::auth::{PeerScope, PeerTokenClaims};
use crate::domain::triage::{TriageDag, TriagePatchError};
use crate::now_ms;
use crate::providers::acp::configure_child_safety;
use crate::routers::{cas_outcome_response, coordinator_err_response, err_json};
use crate::store::meta_store::SessionMetaEntry;

pub(crate) async fn reply_dialog(
    State(ctx): State<AppContext>,
    AxumPath(request_id): AxumPath<String>,
    Json(req): Json<DialogReplyRequest>,
) -> Response {
    match ctx.resolve_dialog_op(request_id, req.choice) {
        Ok(outcome) => cas_outcome_response(outcome),
        Err(err) => coordinator_err_response(err),
    }
}

pub(crate) async fn reply_elicitation(
    State(ctx): State<AppContext>,
    AxumPath(request_id): AxumPath<String>,
    Json(req): Json<ElicitationReplyRequest>,
) -> Response {
    match ctx.resolve_elicitation_op(request_id, req) {
        Ok(outcome) => cas_outcome_response(outcome),
        Err(err) => coordinator_err_response(err),
    }
}

pub(crate) async fn toast_action(
    State(ctx): State<AppContext>,
    AxumPath(toast_id): AxumPath<String>,
    Json(req): Json<ActionReplyRequest>,
) -> Response {
    let outcome = ctx
        .resolve_toast_action_op(&toast_id, &req.action_id, req.undo_token.as_deref())
        .await;
    cas_outcome_response(outcome)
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
    if claims.scope != PeerScope::OrganizerTriage {
        return err_json(StatusCode::FORBIDDEN, "organizer_triage scope required");
    }
    if claims.sid.as_str().starts_with("sess-") {
        let has_cap = ctx
            .meta_store
            .read()
            .sessions
            .get(&claims.sid)
            .is_some_and(|entry| entry.lifecycle.is_active() && entry.organizer_triage);
        if !has_cap {
            return err_json(
                StatusCode::FORBIDDEN,
                "organizer_triage capability revoked",
            );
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
            return err_json(StatusCode::NOT_FOUND, "not found");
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
        Err(TriagePatchError::NotFound) => err_json(StatusCode::NOT_FOUND, "not found"),
        Err(TriagePatchError::Conflict { latest }) => {
            (StatusCode::CONFLICT, Json(*latest)).into_response()
        }
        Err(TriagePatchError::Unprocessable(msg)) => {
            err_json(StatusCode::UNPROCESSABLE_ENTITY, msg)
        }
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
        heavy_next: entry.triage.heavy_next,
        disposition: entry.triage.disposition,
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
            return err_json(StatusCode::NOT_FOUND, "not found");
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
        heavy_next: entry.triage.heavy_next,
        disposition: entry.triage.disposition,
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
