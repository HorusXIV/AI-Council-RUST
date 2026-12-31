#!/usr/bin/env bash
# Checks the benchmark tasks: the hidden tests have to fail before the solution and pass with it.
set -u

here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
root=$(dirname "$here")

if ! command -v cargo >/dev/null 2>&1; then
    echo "skipped: cargo is not installed" >&2
    exit 0
fi

cd "$root" || exit 1
if [ "$#" -gt 0 ]; then
    export CHECK_BENCHMARK_TASKS="$*"
else
    unset CHECK_BENCHMARK_TASKS
fi
exec cargo test --test it_benchmark_tasks -- --nocapture
