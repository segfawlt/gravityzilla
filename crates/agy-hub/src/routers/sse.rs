use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use agy_protocol::config_dto::PublicRuntimeConfig;
use agy_protocol::wire::{BootstrapResponse, HubEnvelope, HubPayload};
use axum::Json;
use axum::extract::{Query, State};
use axum::http::HeaderMap;
use axum::response::sse::{Event, KeepAlive, Sse};
use futures_util::stream::{self, Stream};
use serde::Deserialize;
use tokio::sync::broadcast;

use crate::{AppContext, SSE_KEEPALIVE_SECS, now_ms};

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
