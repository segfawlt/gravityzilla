pub mod agent_peers;
pub mod operator_unix;
pub mod remote_tcp;

mod operator;
mod sessions;
mod sse;
mod triage_peers;
mod turns;

use axum::Json;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};

use crate::coordinator::CoordinatorErr;

pub(crate) const PROMPT_BODY_LIMIT_BYTES: usize = 20 * 1024 * 1024;

pub(crate) use operator::{
    agy_command, agy_command_remote, browse_folders, focus_session_operator, get_config,
    get_config_remote, get_folders, get_web_chats, open_web_chat, pin_model,
    resolve_launch_cwd_handler, unpin_model, update_config, update_config_remote, workspaces,
};
pub(crate) use sessions::{
    archive_session, create_session_operator, create_session_remote, delete_session, get_session,
    get_session_margin, mark_session_read, rename_session, set_capabilities, unarchive_session,
};
pub(crate) use sse::{bootstrap, bootstrap_remote, events_sse, events_sse_remote, health};
pub(crate) use triage_peers::{
    get_peer_detail_agent, get_peer_detail_operator, get_peers_agent, get_peers_operator,
    patch_triage_agent, patch_triage_operator, patch_triage_remote, reply_dialog,
    reply_elicitation, toast_action,
};
pub(crate) use turns::{
    btw_action, cancel_turn, patch_model, queue_action, redo_turn, revert_turn, send_prompt,
};

pub(crate) fn decode_percent(raw: &str) -> String {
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

pub(crate) fn err_json(status: StatusCode, msg: impl Into<String>) -> Response {
    (status, Json(serde_json::json!({ "error": msg.into() }))).into_response()
}

pub(crate) fn coordinator_err_response(err: CoordinatorErr) -> Response {
    match err {
        CoordinatorErr::Empty(status) => status.into_response(),
        CoordinatorErr::Json(status, body) => (status, Json(body)).into_response(),
    }
}

pub(crate) fn cas_outcome_response(outcome: agy_protocol::session::CasOutcome) -> Response {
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
