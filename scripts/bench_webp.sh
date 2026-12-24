#!/usr/bin/env bash
# WebP/crop limits and codec tests under the Cargo feature pureonly.
set -euo pipefail
cargo test --lib --no-default-features --features pureonly
