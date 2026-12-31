#!/bin/sh
# All checks: build, Rust tests and web tests. Runs all three and fails if any of them fails.
cd "$(dirname "$0")/.." || exit 1
failed=0
cargo build || failed=1
cargo test || failed=1
node --test tests/web/*.test.mjs || failed=1
exit "$failed"
