#!/usr/bin/env bash
# Run from desktop/updater under agent-env. No signing identity or live feed.
set -euo pipefail
work="$(mktemp -d "${TMPDIR:?}/selector-pins.XXXXXXXX")"
trap 'rm -rf -- "$work"' EXIT

expect_refusal() {
    local expected="$1"
    shift
    if "$@" >"$work/check.log" 2>&1 || ! grep -Fq "$expected" "$work/check.log"; then
        cat "$work/check.log" >&2
        exit 1
    fi
    echo "Refused as expected ($expected)"
}

release=(cargo check --locked --release)
EVB_REHEARSAL_ORIGIN=http://localhost EVB_REHEARSAL_CA_DER=/missing "${release[@]}"
expect_refusal 'fixture trust is restricted' "${release[@]}" --features fixture
expect_refusal 'fixture trust is restricted' env CARGO_PROFILE_RELEASE_DEBUG_ASSERTIONS=true "${release[@]}" --features fixture
