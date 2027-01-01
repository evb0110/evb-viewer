#!/usr/bin/env bash
# Compiles and runs only the desktop tests that match the given `cargo test` filters.
# It takes about half the memory and time of compiling every test. Fails if a filter runs nothing.
#   scripts/test-only.sh viewport::find pilot_edit::tests::one_test
set -euo pipefail
cd "$(dirname "$0")/.."
(($#)) || { echo 'Name at least one test or module.' >&2; exit 2; }
log="$(mktemp)"
trap 'rm -f "$log"' EXIT
# The assistant tests start this program.
cargo build --locked -p evb-desktop --example fake-provider
EVB_TESTS="$*" cargo test --locked -p evb-desktop --bin evb-viewer-next -- "$@" | tee "$log"
for filter in "$@"; do
  grep -E '^test .* \.\.\. ' "$log" | grep -v '\.\.\. ignored' | grep -F -- "$filter" >/dev/null ||
    { echo "No test ran for: $filter" >&2; exit 1; }
done
