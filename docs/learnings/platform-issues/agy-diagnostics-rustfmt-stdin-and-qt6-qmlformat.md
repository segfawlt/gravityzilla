---
title: Single-File Rust and QML Diagnostics Need rustfmt Stdin Mode and Off-PATH Qt6 qmlformat
category: platform-issues
module: bin/agy-diagnostics
tags: [diagnostics, rust, rustfmt, qml, qmlformat, qt6, arch-linux, cargo-edition]
problem_type: platform-issue
date: 2026-12-30
---

# Single-File Rust and QML Diagnostics Need rustfmt Stdin Mode and Off-PATH Qt6 qmlformat

## Problem

Adding sub-50ms post-edit syntax checks for Rust (`.rs`) and QML (`.qml`) in `bin/agy-diagnostics` runs into three host-tooling traps that break naive invocations of `rustfmt` and `qmllint`/`qmlformat`.

## Symptoms

- Passing a `.rs` file path directly to `rustfmt` traverses child `mod` files and can leave unintended changes on disk if formatting flags change.
- Hardcoding `--edition 2024` rejects valid Rust 2021 identifiers such as `gen` inside Cargo workspace subcrates that declare `edition.workspace = true`.
- Calling `qmllint` on Quickshell `.qml` files takes ~201ms and emits false `qs.Common` import warnings without `-I` module paths.
- Looking up `qmlformat` only with `shutil.which("qmlformat")` misses Qt6's binary on Arch Linux, where it lives at `/usr/lib/qt6/bin/qmlformat` off default `PATH`.

## Solution

- **Rust (`check_rust`):** Pipe file bytes over stdin (`input=raw_bytes`, `stdout=subprocess.DEVNULL`) to `rustfmt --edition <ed>` so it parses only the edited buffer with zero disk writes or `mod` traversal. Walk up to 8 parent directories for `Cargo.toml` matching `edition = "2015|2018|2021|2024"` (stopping after a `.git` root) so workspace subcrates using `edition.workspace = true` inherit the workspace edition.
- **QML (`check_qml`):** Probe `shutil.which("qmlformat")`, `shutil.which("qmlformat-qt6")`, and fixed Qt6 locations (`/usr/lib/qt6/bin/qmlformat`, `/usr/lib64/qt6/bin/qmlformat`, `/usr/lib/qt6/libexec/qmlformat`). Run `qmlformat <path>` with `stdout=subprocess.DEVNULL` and never pass `-i`/`--inplace`.
- **QML `.js` exemption:** Leave `.pragma`/`.import`/`qmldir` sibling `.js` files exempted from both `bun-js` and `qmlformat` so they check only merge-conflict markers.

## Why This Works

`rustfmt` over stdin invokes `rustc_parse` solely on the piped buffer in 12–26ms and ignores style diffs on exit code 0. Qt6 `qmlformat` validates QML syntax without resolving external import graphs in 9–54ms (verified across 1,434 Quickshell `.qml` files and 103 Rust crate files with zero false positives).

## Prevention

Keep `test_rust_syntax_valid_unformatted_and_workspace_edition` (testing `let gen = 7;` in a workspace `edition = "2021"` subcrate and non-mutating reads) and `test_qml_syntax_error_and_checker_disable` in `config/plugins/diagnostics/tests/test_diagnostics.py`.

## References

0
