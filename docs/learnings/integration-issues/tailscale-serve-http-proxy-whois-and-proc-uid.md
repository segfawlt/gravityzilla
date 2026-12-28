---
title: Tailscale Serve HTTP Reverse Proxy Omits Loopback Ports From proxymap WhoIs
category: integration-issues
module: crates/agy-hub/src/domain/auth.rs
tags: [tailscale, serve, whois, proc-net-tcp, x-forwarded-for, auth, reverse-proxy]
problem_type: integration-issue
date: 2026-12-29
---

# Tailscale Serve HTTP Reverse Proxy Omits Loopback Ports From proxymap WhoIs

## Problem

Remote requests forwarded by `tailscale serve --bg --https=9443 http://127.0.0.1:8788` returned `HTTP 503 {"error":"tailscale unavailable"}` even though both devices belonged to the same Tailscale owner login and mocked unit tests passed.

## Symptoms

- `curl -i https://archlinux.tail2deb33.ts.net:9443/v1/health` returned `HTTP/2 503 {"error":"tailscale unavailable"}`.
- Android stayed stuck on `Reconnecting...` with `Host Tailscale daemon unavailable (503)`.
- On an established loopback socket (`127.0.0.1:8788 <-> 127.0.0.1:33348`), `tailscale whois --json 127.0.0.1:33348` exited `1` with `peer not found`, while `tailscale whois --json 100.98.208.66` and the IPv6 Tailscale address returned the owner login.
- `/proc/net/tcp` recorded the client side of the established loopback connection (`42254 -> 8788`, state `01`) as owned by `uid=0` (`tailscaled`).

## What Didn't Work

Calling `tailscale whois --json 127.0.0.1:<ephemeral_port>` per accepted socket works only when `tailscaled` registers that loopback port in `proxymap`. Under `tailscaled 1.106.6` HTTP reverse proxying (`tailscale serve --https=9443 http://127.0.0.1:8788`), pooled Go `http.Transport` connections do not register ephemeral ports in `proxymap`.

## Solution

In `crates/agy-hub/src/domain/auth.rs`:

1. Read the client loopback socket UID from `/proc/net/tcp` (with `/proc/net/tcp6` IPv4-mapped fallback) inside `tokio::task::spawn_blocking`, matching `local=peer_addr`, `rem=local_addr`, and `state == "01"` (`TCP_ESTABLISHED`).
2. Treat the peer as a privileged reverse proxy only when `peer_uid == Some(0)` and `geteuid() != 0`.
3. Keep `Tailscale-Funnel-Request` rejection (`403`) and single `Tailscale-User-Login` owner matching before trusting the proxy path.
4. For privileged proxy sockets, validate the rightmost non-empty `X-Forwarded-For` IP (rejecting control characters, invalid UTF-8, empty values, and loopback IPs with `403`) and verify it via `tailscale whois --json <bare_ip>`.
5. Cache IP-to-login lookups with a TTL in `CachedTailscaleAuth`, dropping the cache mutex before awaiting the CLI and never caching errors.
6. Preserve the existing per-connection `whois_login(peer_addr)` check for non-root peers so direct unprivileged loopback spoofing fails closed.

## Why This Works

Checking `uid == 0` in `/proc/net/tcp{,6}` prevents unprivileged local processes from spoofing `Tailscale-User-Login` or `X-Forwarded-For` on `127.0.0.1:8788`. Checking `X-Forwarded-For` per request via `tailscale whois --json <ip>` prevents a pooled keep-alive proxy connection from reusing one peer's identity for another peer.

## Prevention

- Never rely solely on mocked `TailscaleStatusProvider` tests for `tailscale serve` auth changes; verify against live `tailscale serve --https=9443` and test a direct unprivileged loopback spoof (`127.0.0.1:8788`).
- Keep `tailscale serve` targeting `127.0.0.1:8788` in HTTP mode only; raw `--tcp` forwarding does not strip or inject `Tailscale-User-Login` or `X-Forwarded-For` (`agy_remote.rs::is_serve_active` should not accept raw `TCPForward`).
- Test both `/proc/net/tcp{,6}` column parsing (`local`, `rem`, `state=01`, `uid` at column 7) and live loopback lookup (`live_loopback_proc_net_tcp_lookup_matches_current_euid`).

## References

0
