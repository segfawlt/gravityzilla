---
title: Hyper HTTP/1.1 TLS Keep-Alive Pooling Against Tailscale Serve Requires ALPN Pinning and Close Guards
category: integration-issues
module: crates/agy-tui/src/client.rs
tags: [rust, hyper, rustls, alpn, tailscale, serve, keep-alive, pooling, sse, timeout]
problem_type: integration-issue
date: 2026-12-29
---

# Hyper HTTP/1.1 TLS Keep-Alive Pooling Against Tailscale Serve Requires ALPN Pinning and Close Guards

## Problem

`agy-tui` connects remotely to `tailscale serve` HTTPS (`:9443`) using `hyper::client::conn::http1` and `tokio-rustls`. Without HTTP/1.1 ALPN pinning, strict pool lifecycle rules, and upload-sized timeouts, TLS negotiation, pooled reuse, and large attachment uploads break or stall. Related auth background lives in [tailscale-serve-http-proxy-whois-and-proc-uid.md](./tailscale-serve-http-proxy-whois-and-proc-uid.md).

## Symptoms

- Servers advertising `h2` ahead of `http/1.1` (including `tailscale serve`) negotiate HTTP/2 unless the client pins ALPN, causing `hyper::client::conn::http1` handshakes or frames to fail.
- Pooling SSE (`/v1/events`) alongside REST requests exhausts or wedges the idle sender pool on long-lived streams.
- Re-pooling responses that include `Connection: close` causes the next REST call to fail on a closing socket before the background connection task marks `is_closed()`.
- Wrapping a `20 MiB` prompt or `/btw` attachment upload in the default `5s` `REQUEST_TIMEOUT` times out over Tailscale or DERP relays.

## What Didn't Work

Relying only on `sender.is_closed()` after `send_request()` fails to catch half-closed idle sockets and `Connection: close` headers. Retrying every failed pooled `send_request()` would duplicate non-idempotent `POST` prompts.

## Solution

In `crates/agy-tui/src/client.rs`:

1. Set `cfg.alpn_protocols = vec![b"http/1.1".to_vec()]` on `rustls::ClientConfig` (`aws_lc_rs` provider with `webpki_roots`).
2. Keep the `idle_pool` `std::sync::Mutex` strictly synchronous (never held across `.await`), cap idle connections (`4`) and TTL (`45s`), and pass `use_pool = false` from `stream_events_with_timeout` so SSE always gets a dedicated connection.
3. Return the `PooledHttpsHandle` to `idle_pool` only when `response_requests_close(&headers)` is `false` and `body.collect()` succeeds cleanly.
4. Retry once on a fresh TLS connection after a closed, incomplete, or canceled pooled `send_request()` only for idempotent `GET`/`HEAD` requests.
5. Pass `UPLOAD_REQUEST_TIMEOUT` (`30s`) on `send_prompt` and `btw_action_with_status` while keeping `CONNECT_TIMEOUT` and default `REQUEST_TIMEOUT` at `5s`.
6. Match `Host` to the endpoint authority (`host` for port `443`, `host:port` otherwise) and emit `content-length` on `POST`/`PUT`/`PATCH` and non-empty bodies.

## Why This Works

Pinning ALPN forces `tailscale serve` onto HTTP/1.1 so `hyper`'s HTTP/1.1 connection driver matches the negotiated wire protocol. Returning handles only after full body collection without `Connection: close` prevents stale-connection steals and partial-stream corruption, while gating retries to `GET`/`HEAD` prevents double-sending prompts.

## Prevention

- Test TLS clients against a `tokio_rustls::TlsAcceptor` whose `alpn_protocols` lists `["h2", "http/1.1"]` in server-preference order (`crates/agy-tui/tests/live_hub_e2e.rs::remote_https_tls_pooling_sse_isolation_and_unreachable_fail_fast`).
- Assert exact TCP accept counts (`2`: one pooled REST connection reused across sequential calls plus one dedicated SSE connection).
- Keep non-idempotent upload routes on an explicit upload timeout whenever raising Axum `DefaultBodyLimit` above `2 MiB`.

## References

0
