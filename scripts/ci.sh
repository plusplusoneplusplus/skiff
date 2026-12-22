#!/usr/bin/env bash
# The CI gate for skiff: formatting, clippy and tests, with the native host
# (the platform's WebView2 or WKWebView backend and the `skiff` binary) and
# without it (the portable contracts only). Run it from the repo root.
set -euo pipefail

step() { echo "::endgroup::"; echo "::group::$*"; }
echo "::group::Check formatting"
cargo fmt --all -- --check

step "Lint"
cargo clippy --workspace --locked --all-targets -- -D warnings
cargo clippy --workspace --locked --no-default-features --all-targets -- -D warnings

step "Tests, with and without the native host"
cargo test --workspace --locked
cargo test --workspace --locked --no-default-features

step "Build the helper"
cargo build --locked --release
echo "::endgroup::"
