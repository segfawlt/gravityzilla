use agy_protocol::wire::{
    BtwActionRequest, PatchSessionModelRequest, QueueActionRequest, SendPromptRequest,
};
use axum::Json;
use axum::extract::{Path as AxumPath, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};

use crate::AppContext;
use crate::routers::coordinator_err_response;

pub(crate) async fn send_prompt(
    State(ctx): State<AppContext>,
    AxumPath(id): AxumPath<String>,
    Json(req): Json<SendPromptRequest>,
) -> Response {
    match ctx.send_prompt_op(id, req).await {
        Ok(body) => (StatusCode::ACCEPTED, Json(body)).into_response(),
        Err(err) => coordinator_err_response(err),
    }
}

pub(crate) async fn cancel_turn(
    State(ctx): State<AppContext>,
    AxumPath(id): AxumPath<String>,
) -> Response {
    match ctx.cancel_turn_op(id) {
        Ok(summary) => (StatusCode::OK, Json(summary)).into_response(),
        Err(err) => coordinator_err_response(err),
    }
}

pub(crate) async fn revert_turn(
    State(ctx): State<AppContext>,
    AxumPath(id): AxumPath<String>,
) -> Response {
    match ctx.revert_turn_op(id).await {
        Ok(resp) => (StatusCode::OK, Json(resp)).into_response(),
        Err(err) => coordinator_err_response(err),
    }
}

pub(crate) async fn redo_turn(
    State(ctx): State<AppContext>,
    AxumPath(id): AxumPath<String>,
) -> Response {
    match ctx.redo_turn_op(id).await {
        Ok(resp) => (StatusCode::OK, Json(resp)).into_response(),
        Err(err) => coordinator_err_response(err),
    }
}

pub(crate) async fn queue_action(
    State(ctx): State<AppContext>,
    AxumPath(id): AxumPath<String>,
    Json(req): Json<QueueActionRequest>,
) -> Response {
    match ctx.queue_action_op(id, req) {
        Ok(resp) => (StatusCode::OK, Json(resp)).into_response(),
        Err(err) => coordinator_err_response(err),
    }
}

pub(crate) async fn patch_model(
    State(ctx): State<AppContext>,
    AxumPath(id): AxumPath<String>,
    Json(req): Json<PatchSessionModelRequest>,
) -> Response {
    match ctx.patch_model_op(id, req) {
        Ok(summary) => (StatusCode::OK, Json(summary)).into_response(),
        Err(err) => coordinator_err_response(err),
    }
}

pub(crate) async fn btw_action(
    State(ctx): State<AppContext>,
    AxumPath(id): AxumPath<String>,
    Json(req): Json<BtwActionRequest>,
) -> Response {
    match ctx.btw_action_op(id, req).await {
        Ok(resp) => (StatusCode::OK, Json(resp)).into_response(),
        Err(err) => coordinator_err_response(err),
    }
}
