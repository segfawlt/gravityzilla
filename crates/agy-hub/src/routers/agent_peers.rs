use axum::Router;
use axum::extract::State;
use axum::http::{Request, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, patch};
use axum::Json;

use crate::AppContext;
use crate::domain::auth::extract_bearer_token;
use crate::routers::{
    get_peer_detail_agent, get_peers_agent, health, patch_triage_agent,
};

async fn peer_auth_middleware(
    State(ctx): State<AppContext>,
    mut req: Request<axum::body::Body>,
    next: Next,
) -> Response {
    let Some(token) = extract_bearer_token(req.headers()) else {
        return (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({ "error": "missing bearer token" })),
        )
            .into_response();
    };
    let Ok(claims) = ctx.peer_signer.verify(token) else {
        return (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({ "error": "invalid peer token" })),
        )
            .into_response();
    };
    if claims.sid.as_str().starts_with("sess-") {
        let active = ctx
            .meta_store
            .read()
            .sessions
            .get(&claims.sid)
            .is_some_and(|entry| entry.lifecycle.is_active());
        if !active {
            return (
                StatusCode::UNAUTHORIZED,
                Json(serde_json::json!({ "error": "caller session not active" })),
            )
                .into_response();
        }
    }
    req.extensions_mut().insert(claims);
    next.run(req).await
}

pub fn build_agent_peers_router(ctx: AppContext) -> Router {
    Router::new()
        .route("/v1/health", get(health))
        .route("/v1/peers", get(get_peers_agent))
        .route("/v1/peers/{id}", get(get_peer_detail_agent))
        .route("/v1/sessions/{id}/triage", patch(patch_triage_agent))
        .with_state(ctx.clone())
        .layer(middleware::from_fn_with_state(ctx, peer_auth_middleware))
}
