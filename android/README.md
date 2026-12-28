# gravityzilla Android Client

This directory contains the native Android client for `gravityzilla`. It connects to your PC `agy-hub` daemon over Tailscale HTTPS on port `9443` and gives you an OpenCode-style mobile workspace for active sessions and `/btw` side chats.

## Prerequisites

1. Run `agy-hub` and `agy-remote` on your PC so Tailscale serves `https://<pc>.<tailnet>.ts.net:9443` to `127.0.0.1:8788`.
2. Connect your Android 9+ phone to the official Tailscale Android app under the same Tailscale owner login.
3. Keep Tailscale Funnel disabled on port `9443` because `agy-hub` rejects public Funnel headers with `HTTP 403`.

## Module Layout

- `:core:wire` defines `kotlinx.serialization` DTOs verified against Rust golden JSON fixtures in `../shared/wire-fixtures/`.
- `:core:replica` owns the deterministic session replica store, hydration buffer, frame coalescer, and foreground read-receipt gate.
- `:core:net` provides the `OkHttp` REST and `okhttp-sse` transport sharing one connection pool so Tailscale `whois` runs once per socket.
- `:core:ui` contains the OpenCode Mobile design system, 47 desktop themes plus System dynamic theme, Inter and OpenMono typography, motion primitives, icons, and streaming markdown renderer.
- `:app` renders the Jetpack Compose workspace with the edge-pan drawer, responsive sidebar, transcript view, `/btw` panel, request dock, and settings.

## Build and Test

Install JDK 17, Gradle 8.11.1, and Android SDK Platform 35 with `ANDROID_HOME` pointing to your SDK root. Run all unit tests, lint checks, and debug APK assembly from the repository root:

```bash
gradle --no-daemon -p android \
  :core:wire:test \
  :core:replica:test \
  :core:net:test \
  :core:ui:testDebugUnitTest \
  :core:ui:lintDebug \
  :app:testDebugUnitTest \
  :app:lintDebug \
  :app:assembleDebug
```

The debug APK writes to `android/app/build/outputs/apk/debug/app-debug.apk`.

## Updating Wire Fixtures

Whenever `crates/agy-protocol` changes a remote wire struct or enum, regenerate the shared golden JSON fixtures and re-run both test suites:

```bash
AGY_UPDATE_WIRE_FIXTURES=1 cargo test -p agy-protocol --test wire_fixtures
gradle --no-daemon -p android :core:wire:test :core:replica:test
```
