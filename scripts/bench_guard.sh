#!/usr/bin/env bash
# Hot-path guardrail run in CI (no local Rust toolchain is required by
# contributors; CI runs this after the regular debug test suite).
set -euo pipefail
cargo test --release --lib
