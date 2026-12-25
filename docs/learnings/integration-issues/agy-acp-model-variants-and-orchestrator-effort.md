---
title: Collapse agy acp availableModels Variants and Block Orchestrator Effort Leaks
category: integration-issues
module: crates/agy-hub/src/acp_worker.rs
tags: [agy-acp, model-picker, catalog, orchestrator, reasoning-effort, rust, agy-hub]
problem_type: integration-issue
date: 2026-12-26
---

# Collapse agy acp availableModels Variants and Block Orchestrator Effort Leaks

## Problem

Outside a live session, `agy-tui` loaded the clean base model catalog from `antigravity/catalog.json`. Once a session spawned `agy acp`, `parse_models` appended raw per-effort entries from `/models/availableModels` alongside `configOptions[id="model"]` choices, persisted the polluted rows to `~/.local/state/agy/catalog.json`, and leaked reasoning effort labels and `thought_level` RPC calls onto Orchestrator and other non-reasoning models.

## Symptoms

- In-session model picker inflated from 8 Antigravity base models (13 total) to 29 rows (34 total), showing duplicates such as `Gemini Neon (High)`, `Gemini Neon (XHigh)`, and `Claude Opus 5.5 (Low)` with `—` effort pills.
- Active `Orchestrator (Carbon)` / `Orchestrator (Neon)` sessions displayed `(medium)` in the center header and `· medium` in the footer, and `agy-hub` sent `session/set_config_option("thought_level", ...)` even when Orchestrator was selected.

## What Didn't Work

- Relying only on `parse_models` fixes left already-persisted `~/.local/state/agy/catalog.json` polluted across daemon restarts.
- Checking `current_model == Some(id)` before `is_non_reasoning_orchestrator` allowed Orchestrator to inherit `default_efforts` whenever it was the active model.
- Relying on `clamp_effort(desired, &[])` left `desired` unchanged because empty `supported_efforts` short-circuited to returning `desired`.
- Checking only `is_non_reasoning_orchestrator_id(&init.model_id)` in `spawn_and_handshake` still sent `thought_level` for non-orchestrator non-reasoning models because `sv`'s `configOptions` reflected the agent's pre-switch initial model.

## Solution

- Added shared helpers in `crates/agy-core/src/picker_state.rs`: `is_non_reasoning_orchestrator_id`, `split_antigravity_effort_variant` (matching exact canonical ACP suffixes only, rejecting loose aliases like `"min"`), and `sanitize_antigravity_models` (collapsing `{base}-{effort}` rows into base models and clearing Orchestrator efforts).
- Updated `parse_models` in `crates/agy-hub/src/acp_worker.rs` to match `pi/pi-antigravity-cli-acp/src/catalog.ts`: flatten nested `configOptions` groups, build rows exclusively from `configOptions[category|id="model"]` when non-empty (using `/models/availableModels` only to derive `supported_efforts`), check `is_non_reasoning_orchestrator_id` first, and run `sanitize_antigravity_models`.
- Applied `sanitize_antigravity_models` in `load_antigravity_catalog_strict` and `load_state_catalog`, and cleared Orchestrator efforts in `load_models_json_strict`.
- Guarded `spawn_and_handshake` against pre-switch `configOptions` by verifying `target_model.supported_efforts.contains(&init.effort)` before sending `thought_level`, matched `category` / `"effort"` aliases in `handle_update`, guarded `update_model` and `apply_promoted_switch` against non-reasoning models, and hid effort labels plus refused `/effort` and `Alt+M` via `App::session_supports_reasoning`.

## Why This Works

Antigravity ACP emits per-effort variants in `/models/availableModels` outside the typed `configOptions` schema. Treating `configOptions` as the authoritative selectable list, sanitizing both disk caches and live updates, and gating `thought_level` and UI display on the target model's resolved `supported_efforts` eliminates both catalog drift and effort leaks across restarts.

## Prevention

- Test `parse_models` with real-shaped `availableModels` effort variants plus `configOptions[id="model"]` whose `currentValue` is `"gemini-pro-orchestrator"` with non-empty `thought_level` options.
- Test `load_antigravity_catalog_strict` and `sanitize_antigravity_models` with polluted duplicate rows and non-canonical suffixes (e.g. `gemini-4-carbon-min`).
- Assert active Orchestrator render output omits `(medium)` and `· medium`, and `/effort` / `Alt+M` emit zero `UpdateModel` commands.

## References

0
