use agy_protocol::wire::{
    CreateSessionRequest, MarkReadRequest, RenameSessionRequest, SetCapabilitiesRequest,
};
use axum::Json;
use axum::extract::{Path as AxumPath, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde::Deserialize;

use crate::AppContext;
use crate::routers::{coordinator_err_response, err_json};

pub(crate) async fn create_session_operator(
    State(ctx): State<AppContext>,
    Json(req): Json<CreateSessionRequest>,
) -> Response {
    match ctx.create_session_op(req, true).await {
        Ok(summary) => (StatusCode::CREATED, Json(summary)).into_response(),
        Err(err) => coordinator_err_response(err),
    }
}

pub(crate) async fn create_session_remote(
    State(ctx): State<AppContext>,
    Json(req): Json<CreateSessionRequest>,
) -> Response {
    if req.organizer_triage {
        return err_json(
            StatusCode::FORBIDDEN,
            "organizer_triage requires local operator socket",
        );
    }
    match ctx.create_session_op(req, false).await {
        Ok(summary) => (StatusCode::CREATED, Json(summary)).into_response(),
        Err(err) => coordinator_err_response(err),
    }
}

#[derive(Deserialize)]
pub(crate) struct GetSessionQuery {
    limit: Option<usize>,
    before_id: Option<String>,
}

pub(crate) async fn get_session(
    State(ctx): State<AppContext>,
    AxumPath(id): AxumPath<String>,
    Query(query): Query<GetSessionQuery>,
) -> Response {
    match ctx
        .get_session_detail_op(&id, query.limit, query.before_id.as_deref())
        .await
    {
        Ok((envelope, cursor)) => {
            let mut resp = (StatusCode::OK, Json(envelope)).into_response();
            if let Ok(val) = axum::http::HeaderValue::from_str(&cursor) {
                resp.headers_mut().insert("x-agy-snapshot-seq", val);
            }
            resp
        }
        Err(err) => coordinator_err_response(err),
    }
}

pub(crate) async fn get_session_margin(
    State(ctx): State<AppContext>,
    AxumPath(id): AxumPath<String>,
) -> Response {
    match ctx.refresh_session_margin_op(&id) {
        Ok(full_margin) => (StatusCode::OK, Json(full_margin)).into_response(),
        Err(err) => coordinator_err_response(err),
    }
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
    match ctx
        .delete_session_op(id, query.expected_rev, query.only_if_empty)
        .await
    {
        Ok(()) => (StatusCode::OK, Json(serde_json::json!({ "deleted": true }))).into_response(),
        Err(err) => coordinator_err_response(err),
    }
}

pub(crate) async fn mark_session_read(
    State(ctx): State<AppContext>,
    AxumPath(id): AxumPath<String>,
    Json(req): Json<MarkReadRequest>,
) -> Response {
    match ctx.mark_session_read_op(&id, req.up_to_seq) {
        Ok(summary) => (StatusCode::OK, Json(summary)).into_response(),
        Err(err) => coordinator_err_response(err),
    }
}

pub(crate) async fn rename_session(
    State(ctx): State<AppContext>,
    AxumPath(id): AxumPath<String>,
    Json(req): Json<RenameSessionRequest>,
) -> Response {
    match ctx.rename_session_op(&id, &req.title) {
        Ok(summary) => (StatusCode::OK, Json(summary)).into_response(),
        Err(err) => coordinator_err_response(err),
    }
}

pub(crate) async fn archive_session(
    State(ctx): State<AppContext>,
    AxumPath(id): AxumPath<String>,
) -> Response {
    match ctx.archive_session_op(id) {
        Ok(summary) => (StatusCode::OK, Json(summary)).into_response(),
        Err(err) => coordinator_err_response(err),
    }
}

pub(crate) async fn unarchive_session(
    State(ctx): State<AppContext>,
    AxumPath(id): AxumPath<String>,
) -> Response {
    match ctx.unarchive_session_op(&id) {
        Ok(summary) => (StatusCode::OK, Json(summary)).into_response(),
        Err(err) => coordinator_err_response(err),
    }
}

pub(crate) async fn set_capabilities(
    State(ctx): State<AppContext>,
    AxumPath(id): AxumPath<String>,
    Json(req): Json<SetCapabilitiesRequest>,
) -> Response {
    match ctx.set_capabilities_op(id, req.organizer_triage) {
        Ok(summary) => (StatusCode::OK, Json(summary)).into_response(),
        Err(err) => coordinator_err_response(err),
    }
}
