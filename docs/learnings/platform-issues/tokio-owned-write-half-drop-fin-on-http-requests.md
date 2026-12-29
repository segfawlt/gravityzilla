---
title: Tokio OwnedWriteHalf Drop Sends TCP FIN Immediately and Truncates Large HTTP Responses
category: platform-issues
module: crates/agy-hub/tests/multi_client_and_peers.rs
tags: [tokio, tcp, owned-write-half, fin, http, testing, rust]
problem_type: platform-issue
date: 2026-12-29
---

# Tokio OwnedWriteHalf Drop Sends TCP FIN Immediately and Truncates Large HTTP Responses

## Problem

In `http_req_tcp_large` (`crates/agy-hub/tests/multi_client_and_peers.rs`), sending a `2.5–21.5 MiB` HTTP request body in a spawned task using `tokio::net::TcpStream::into_split()` caused the peer to see an early TCP `FIN` while the client was still reading the response.

## Symptoms

- Large request tests dropped or truncated server responses (`413` or `202`) when the spawned writer task exited and dropped its `OwnedWriteHalf` before `reader.read_to_end` finished.

## What Didn't Work

Dropping `writer` inside the spawned `write_task` after `writer.flush().await` looks safe under `std::net::TcpStream`, but Tokio's `OwnedWriteHalf::drop` invokes `shutdown(Shutdown::Write)` automatically when the half is dropped without reuniting.

## Solution

Return `writer` from `write_task` instead of `()`, bind it in the caller (`let _keep_write_half_open = write_task.await;`) until `reader.read_to_end(&mut resp).await` completes, and only then let `OwnedWriteHalf` drop.

## Why This Works

Returning `OwnedWriteHalf` transfers ownership out of the writer task into the caller's scope, keeping the write half open for the duration of the response read so HTTP servers (such as Axum returning `413 Payload Too Large` early) do not abort on an unexpected client half-close.

## Prevention

- In async Rust HTTP test helpers that split a `TcpStream`, keep the `OwnedWriteHalf` alive until the response read finishes (or call `reunite()` after both halves complete).

## References

0
