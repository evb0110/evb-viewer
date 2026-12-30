#!/usr/bin/env bash
# Compiles and runs only some desktop tests, in about half the memory of compiling them all.
#   scripts/test-only.sh viewport::find pilot_edit::tests::one_test
#     The tests that match these `cargo test` filters. Fails if a filter runs nothing.
#   scripts/test-only.sh 2/3
#     The second of three parts of all tests. The parts can run on different machines.
set -euo pipefail
cd "$(dirname "$0")/.."
(($#)) || { echo 'Name a test, a module or a part such as 1/3.' >&2; exit 2; }
filters=("$@")
if [[ $# == 1 && $1 =~ ^([0-9]+)/([0-9]+)$ ]]; then
  ((10#${BASH_REMATCH[1]} >= 1 && 10#${BASH_REMATCH[1]} <= 10#${BASH_REMATCH[2]})) || { echo "No such part: $1" >&2; exit 2; }
  filters=()
fi
log="$(mktemp)"
trap 'rm -f "$log"' EXIT
# The assistant tests start this program.
cargo build --locked -p evb-desktop --example fake-provider
EVB_TESTS="$*" cargo test --locked -p evb-desktop --bin evb-viewer-next -- ${filters[@]+"${filters[@]}"} | tee "$log"
for filter in ${filters[@]+"${filters[@]}"}; do
  grep -E '^test .* \.\.\. ' "$log" | grep -v '\.\.\. ignored' | grep -qF -- "$filter" ||
    { echo "No test ran for: $filter" >&2; exit 1; }
done
