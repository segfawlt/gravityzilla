use axum::Router;
use axum::extract::DefaultBodyLimit;
use axum::routing::{get, patch, post, put};

use crate::AppContext;
use crate::routers::{
    PROMPT_BODY_LIMIT_BYTES, agy_command, archive_session, bootstrap, browse_folders, btw_action,
    cancel_turn, create_session_operator, delete_session, events_sse, focus_session_operator,
    get_config, get_folders, get_peer_detail_operator, get_peers_operator, get_session,
    get_session_margin, get_web_chats, health, mark_session_read, open_web_chat, patch_model,
    patch_triage_operator, pin_model, queue_action, redo_turn, rename_session, reply_dialog,
    reply_elicitation, resolve_launch_cwd_handler, revert_turn, send_prompt, set_capabilities,
    toast_action, unarchive_session, unpin_model, update_config, workspaces,
};

pub fn build_operator_unix_router(ctx: AppContext) -> Router {
    Router::new()
        .route("/v1/health", get(health))
        .route("/v1/bootstrap", get(bootstrap))
        .route("/v1/events", get(events_sse))
        .route(
            "/v1/sessions",
            post(create_session_operator).layer(DefaultBodyLimit::max(PROMPT_BODY_LIMIT_BYTES)),
        )
        .route("/v1/sessions/{id}", get(get_session).delete(delete_session))
        .route("/v1/sessions/{id}/margin", get(get_session_margin))
        .route("/v1/sessions/{id}/read", post(mark_session_read))
        .route("/v1/sessions/{id}/rename", post(rename_session))
        .route("/v1/sessions/{id}/archive", post(archive_session))
        .route("/v1/sessions/{id}/unarchive", post(unarchive_session))
        .route("/v1/sessions/{id}/focus", post(focus_session_operator))
        .route(
            "/v1/sessions/{id}/prompt",
            post(send_prompt).layer(DefaultBodyLimit::max(PROMPT_BODY_LIMIT_BYTES)),
        )
        .route("/v1/sessions/{id}/cancel", post(cancel_turn))
        .route("/v1/sessions/{id}/revert", post(revert_turn))
        .route("/v1/sessions/{id}/redo", post(redo_turn))
        .route("/v1/sessions/{id}/queue", post(queue_action))
        .route("/v1/sessions/{id}/model", patch(patch_model))
        .route(
            "/v1/sessions/{id}/btw",
            post(btw_action).layer(DefaultBodyLimit::max(PROMPT_BODY_LIMIT_BYTES)),
        )
        .route("/v1/sessions/{id}/triage", patch(patch_triage_operator))
        .route("/v1/sessions/{id}/capabilities", post(set_capabilities))
        .route("/v1/catalog/pins/{*model_id}", put(pin_model).delete(unpin_model))
        .route("/v1/folders", get(get_folders))
        .route("/v1/folders/browse", get(browse_folders))
        .route("/v1/folders/resolve-launch", post(resolve_launch_cwd_handler))
        .route("/v1/dialogs/{request_id}/reply", post(reply_dialog))
        .route("/v1/elicitations/{request_id}/reply", post(reply_elicitation))
        .route("/v1/toasts/{toast_id}/action", post(toast_action))
        .route("/v1/peers", get(get_peers_operator))
        .route("/v1/peers/{id}", get(get_peer_detail_operator))
        .route("/v1/config", get(get_config).post(update_config))
        .route("/v1/workspaces", post(workspaces))
        .route("/v1/agy/command", post(agy_command))
        .route("/v1/web-chats", get(get_web_chats))
        .route("/v1/web-chats/open", post(open_web_chat))
        .with_state(ctx)
}
