use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;

use agy_core::server_config::{
    AUTO_COMPACT_MAX_TOKENS, AUTO_COMPACT_MIN_TOKENS, GeminiWebConfig, ModelEffortConfig,
    PiAgyConfig, PiKeymapsConfig, save_pi_agy_config_to_path,
};
use agy_protocol::config_dto::PublicRuntimeConfig;
use agy_protocol::wire::{
    AgyCommandRequest, AgyCommandResponse, BrowseFoldersResponse, FolderCandidateDto, HubPayload,
    OpenWebChatRequest, ResolveLaunchCwdRequest, WorkspaceActionRequest, WorkspaceActionResponse,
};
use axum::Json;
use axum::extract::{Path as AxumPath, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde::{Deserialize, Serialize};

use crate::AppContext;
use crate::domain::folders::{
    browse_directory, discover_project_folders, filter_and_augment_folders, resolve_launch_cwd,
};
use crate::providers::gemini_web::{list_web_chats_with_refresh, validate_server_url};
use crate::routers::{coordinator_err_response, decode_percent, err_json};
use crate::store::atomic_write_0600;

pub(crate) async fn pin_model(
    State(ctx): State<AppContext>,
    AxumPath(raw_model_id): AxumPath<String>,
) -> Response {
    let model_id = decode_percent(raw_model_id.trim_start_matches('/'));
    if model_id.trim().is_empty() {
        return err_json(StatusCode::BAD_REQUEST, "model_id must not be empty");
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
    (
        StatusCode::OK,
        Json(serde_json::json!({ "pinned_model_ids": pins })),
    )
        .into_response()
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
    (
        StatusCode::OK,
        Json(serde_json::json!({ "pinned_model_ids": pins })),
    )
        .into_response()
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

#[derive(Deserialize)]
pub(crate) struct BrowseFoldersQuery {
    path: Option<String>,
    hidden: Option<bool>,
    preview: Option<String>,
    preview_only: Option<bool>,
}

pub(crate) async fn browse_folders(
    State(ctx): State<AppContext>,
    Query(query): Query<BrowseFoldersQuery>,
) -> Json<BrowseFoldersResponse> {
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
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let show_hidden = query.hidden.unwrap_or(false);
    let preview_only = query.preview_only.unwrap_or(false);
    let resp = tokio::task::spawn_blocking(move || {
        browse_directory(
            query.path.as_deref(),
            show_hidden,
            query.preview.as_deref(),
            preview_only,
            &fallback_cwd,
            &sessions,
            home.as_deref(),
        )
    })
    .await
    .unwrap_or_else(|e| BrowseFoldersResponse {
        current_dir: String::new(),
        display_path: String::new(),
        parent_dir: None,
        readable: false,
        error: Some(format!("browse task failed: {e}")),
        truncated: false,
        parent_entries: Vec::new(),
        entries: Vec::new(),
        preview: None,
    });
    Json(resp)
}

pub(crate) async fn resolve_launch_cwd_handler(
    State(ctx): State<AppContext>,
    Json(req): Json<ResolveLaunchCwdRequest>,
) -> Json<agy_protocol::wire::LaunchCwdAction> {
    let sessions = ctx.meta_store.read().all_summaries_lite();
    let home = std::env::var_os("HOME").map(PathBuf::from);
    Json(resolve_launch_cwd(&req.cwd, home.as_deref(), None, &sessions))
}

fn sanitize_config_for_remote(mut cfg: PiAgyConfig) -> PiAgyConfig {
    cfg.gemini_web = GeminiWebConfig::default();
    cfg.extra.clear();
    cfg.auto_compact.extra.clear();
    cfg.auto_mode.extra.clear();
    cfg.model_effort.extra.clear();
    cfg.gemini_web.extra.clear();
    cfg.session_mux.extra.clear();
    cfg.margin_overview.extra.clear();
    cfg.keymaps.extra.clear();
    cfg
}

fn persist_and_emit_config(ctx: &AppContext, cfg: &PiAgyConfig) -> Result<PiAgyConfig, Response> {
    let _guard = ctx
        .aux_persist_lock
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    persist_and_emit_config_locked(ctx, cfg)
}

fn persist_and_emit_config_locked(
    ctx: &AppContext,
    cfg: &PiAgyConfig,
) -> Result<PiAgyConfig, Response> {
    let saved = save_pi_agy_config_to_path(&ctx.cfg_path, cfg)
        .map_err(|e| err_json(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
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
    Ok(saved)
}

pub(crate) async fn get_config(State(ctx): State<AppContext>) -> Json<PiAgyConfig> {
    Json(ctx.meta_store.read().runtime_config.clone())
}

pub(crate) async fn get_config_remote(State(ctx): State<AppContext>) -> Json<PiAgyConfig> {
    let cfg = ctx.meta_store.read().runtime_config.clone();
    Json(sanitize_config_for_remote(cfg))
}

pub(crate) async fn update_config(
    State(ctx): State<AppContext>,
    Json(mut cfg): Json<PiAgyConfig>,
) -> Response {
    if let Err(msg) = validate_server_url(&cfg.gemini_web.effective_server_url()) {
        return err_json(StatusCode::BAD_REQUEST, msg);
    }
    cfg.auto_compact.threshold_tokens = cfg
        .auto_compact
        .threshold_tokens
        .clamp(AUTO_COMPACT_MIN_TOKENS, AUTO_COMPACT_MAX_TOKENS);
    match persist_and_emit_config(&ctx, &cfg) {
        Ok(saved) => (StatusCode::OK, Json(saved)).into_response(),
        Err(resp) => resp,
    }
}

pub(crate) async fn update_config_remote(
    State(ctx): State<AppContext>,
    Json(incoming): Json<PiAgyConfig>,
) -> Response {
    let _guard = ctx
        .aux_persist_lock
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let mut merged = ctx.meta_store.read().runtime_config.clone();
    merged.auto_compact.enabled = incoming.auto_compact.enabled;
    merged.auto_compact.threshold_tokens = incoming
        .auto_compact
        .threshold_tokens
        .clamp(AUTO_COMPACT_MIN_TOKENS, AUTO_COMPACT_MAX_TOKENS);
    merged.auto_mode.lock = incoming.auto_mode.lock;
    merged.auto_mode.default_mode = incoming.auto_mode.default_mode;
    merged.model_effort = ModelEffortConfig {
        extra: std::mem::take(&mut merged.model_effort.extra),
        ..incoming.model_effort
    };
    merged.keymaps = PiKeymapsConfig {
        extra: std::mem::take(&mut merged.keymaps.extra),
        ..incoming.keymaps
    };
    merged.normalize();
    match persist_and_emit_config_locked(&ctx, &merged) {
        Ok(saved) => (StatusCode::OK, Json(sanitize_config_for_remote(saved))).into_response(),
        Err(resp) => resp,
    }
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
            if let Err(e) = atomic_write_0600(
                &ctx.workspaces_path,
                &serde_json::to_vec(&wf).unwrap_or_default(),
            ) {
                return err_json(StatusCode::INTERNAL_SERVER_ERROR, e.to_string());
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
            if let Err(e) = atomic_write_0600(
                &ctx.workspaces_path,
                &serde_json::to_vec(&wf).unwrap_or_default(),
            ) {
                return err_json(StatusCode::INTERNAL_SERVER_ERROR, e.to_string());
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
            let message = match list_web_chats_with_refresh(&cfg, true).await {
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
                    ..Default::default()
                }),
            )
                .into_response();
        }
        AgyCommandRequest::GwSave => {
            let len = match ctx.save_gw_bindings() {
                Ok(n) => n,
                Err(e) => return err_json(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
            };
            return (
                StatusCode::OK,
                Json(AgyCommandResponse {
                    message: format!("Saved {len} Gemini Web bindings"),
                    ..Default::default()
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
                    ..Default::default()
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
                            ..Default::default()
                        }),
                    )
                        .into_response()
                }
                Err(e) => err_json(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
            };
        }
        AgyCommandRequest::ReloadConfig => {
            let _guard = ctx
                .aux_persist_lock
                .lock()
                .unwrap_or_else(|e| e.into_inner());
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
                    ..Default::default()
                }),
            )
                .into_response();
        }
        AgyCommandRequest::LoadSavedSession {
            ref acp_session_id,
            ref cwd,
            ref title,
        } => {
            return match ctx
                .load_saved_session_op(acp_session_id, cwd, title.as_deref())
                .await
            {
                Ok(summary) => (
                    StatusCode::OK,
                    Json(AgyCommandResponse {
                        message: format!("Loaded session {}", acp_session_id.trim()),
                        loaded_session: Some(summary),
                        ..Default::default()
                    }),
                )
                    .into_response(),
                Err(err) => coordinator_err_response(err),
            };
        }
        AgyCommandRequest::ListTrash => {
            let store = ctx.trash_store.clone();
            let now = crate::now_ms();
            let trashed_sessions = match tokio::task::spawn_blocking(move || store.list_trashed(now))
                .await
            {
                Ok(list) => list,
                Err(e) => return err_json(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
            };
            let count = trashed_sessions.len();
            return (
                StatusCode::OK,
                Json(AgyCommandResponse {
                    message: if count == 0 {
                        "Trash is empty".to_string()
                    } else {
                        format!("{count} session(s) in trash")
                    },
                    trashed_sessions,
                    ..Default::default()
                }),
            )
                .into_response();
        }
        AgyCommandRequest::RestoreTrash { ref session_id } => {
            return match ctx.restore_trashed_session_op(session_id).await {
                Ok(summary) => {
                    let store = ctx.trash_store.clone();
                    let now = crate::now_ms();
                    let trashed_sessions =
                        tokio::task::spawn_blocking(move || store.list_trashed(now))
                            .await
                            .unwrap_or_default();
                    (
                        StatusCode::OK,
                        Json(AgyCommandResponse {
                            message: format!("Restored \"{}\"", summary.title),
                            loaded_session: Some(summary),
                            trashed_sessions,
                            ..Default::default()
                        }),
                    )
                        .into_response()
                }
                Err(err) => coordinator_err_response(err),
            };
        }
        AgyCommandRequest::DeleteTrash { ref session_id } => {
            let sid = agy_protocol::session::SessionId::from(session_id.as_str());
            let store = ctx.trash_store.clone();
            let now = crate::now_ms();
            let del_res = tokio::task::spawn_blocking(move || {
                let removed = store.delete_permanently(&sid)?;
                let trashed_sessions = store.list_trashed(now);
                Ok::<_, std::io::Error>((removed, trashed_sessions))
            })
            .await;
            return match del_res {
                Ok(Ok((removed, trashed_sessions))) => (
                    StatusCode::OK,
                    Json(AgyCommandResponse {
                        message: if removed {
                            "Permanently deleted session".to_string()
                        } else {
                            "Trash entry not found".to_string()
                        },
                        trashed_sessions,
                        ..Default::default()
                    }),
                )
                    .into_response(),
                Ok(Err(e)) => err_json(StatusCode::BAD_REQUEST, e.to_string()),
                Err(e) => err_json(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
            };
        }
        AgyCommandRequest::EmptyTrash => {
            let store = ctx.trash_store.clone();
            let res = tokio::task::spawn_blocking(move || store.empty_trash()).await;
            return match res {
                Ok(Ok(count)) => (
                    StatusCode::OK,
                    Json(AgyCommandResponse {
                        message: format!("Emptied {count} trashed session(s)"),
                        ..Default::default()
                    }),
                )
                    .into_response(),
                Ok(Err(e)) => err_json(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
                Err(e) => err_json(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
            };
        }
        _ => {}
    }

    match ctx.acp_manager().run_agy_command(&req).await {
        Ok(res) => (StatusCode::OK, Json(res)).into_response(),
        Err(e) => err_json(StatusCode::BAD_REQUEST, e),
    }
}

pub(crate) async fn agy_command_remote(
    State(ctx): State<AppContext>,
    Json(req): Json<AgyCommandRequest>,
) -> Response {
    match req {
        AgyCommandRequest::ListSavedSessions { .. }
        | AgyCommandRequest::LoadSavedSession { .. }
        | AgyCommandRequest::ListTrash
        | AgyCommandRequest::RestoreTrash { .. }
        | AgyCommandRequest::RefreshQuota
        | AgyCommandRequest::ReloadConfig => agy_command(State(ctx), Json(req)).await,
        AgyCommandRequest::RotatePeerKey
        | AgyCommandRequest::DeleteTrash { .. }
        | AgyCommandRequest::EmptyTrash
        | AgyCommandRequest::AuthStatus
        | AgyCommandRequest::Logout
        | AgyCommandRequest::GwReload
        | AgyCommandRequest::GwSave => err_json(
            StatusCode::FORBIDDEN,
            "command requires local operator socket",
        ),
    }
}

pub(crate) async fn get_web_chats(State(ctx): State<AppContext>) -> Response {
    let cfg = ctx.meta_store.read().runtime_config.gemini_web.clone();
    match list_web_chats_with_refresh(&cfg, false).await {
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
    match ctx.open_web_chat_op(req).await {
        Ok(summary) => (StatusCode::OK, Json(summary)).into_response(),
        Err(err) => coordinator_err_response(err),
    }
}

pub(crate) async fn focus_session_operator(
    State(ctx): State<AppContext>,
    AxumPath(id): AxumPath<String>,
    Json(req): Json<agy_protocol::wire::FocusSessionRequest>,
) -> Response {
    let origin_client_id = req.origin_client_id.trim();
    if origin_client_id.is_empty()
        || origin_client_id.len() > 128
        || origin_client_id.chars().any(|c| c.is_control())
    {
        return err_json(
            StatusCode::BAD_REQUEST,
            "origin_client_id must be 1..=128 bytes without control characters",
        );
    }
    let focus_seq = {
        let mut meta = ctx.meta_store.write();
        let Some(sid) = meta.resolve_session_id(&id) else {
            return err_json(StatusCode::NOT_FOUND, "not found");
        };
        let Some(entry) = meta.sessions.get(&sid) else {
            return err_json(StatusCode::NOT_FOUND, "not found");
        };
        if !entry.lifecycle.is_active() {
            return err_json(StatusCode::CONFLICT, "session_archived");
        }
        meta.next_focus_seq = meta.next_focus_seq.saturating_add(1);
        let focus_seq = meta.next_focus_seq;
        meta.emit(HubPayload::FocusSession {
            session_id: sid,
            origin_client_id: origin_client_id.to_string(),
            focus_seq,
            focus_composer: req.focus_composer,
        });
        focus_seq
    };
    (
        StatusCode::OK,
        Json(serde_json::json!({ "ok": true, "focus_seq": focus_seq })),
    )
        .into_response()
}
