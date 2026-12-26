#!/usr/bin/env bash
# Run from desktop/updater under agent-env. No signing identity or live feed.
set -euo pipefail
work="$(mktemp -d "${TMPDIR:?}/selector-pins.XXXXXXXX")"
trap 'rm -rf -- "$work"' EXIT
export EVB_APP_VERSION=0.0.1-nightly.20261220.2
export EVB_REHEARSAL_ORIGIN=https://127.0.0.1:4443
export EVB_REHEARSAL_CA_DER="$work/ca.der"
openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:prime256v1 -nodes -days 1 \
    -subj /CN=loopback -keyout "$work/key.pem" -outform DER -out "$EVB_REHEARSAL_CA_DER" 2>"$work/openssl.log"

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
private=("${release[@]}" --features rehearsal-feed)
EVB_REHEARSAL_ORIGIN=http://localhost EVB_REHEARSAL_CA_DER=/missing "${release[@]}"
"${private[@]}"
EVB_APP_VERSION=999.0.1 "${private[@]}"
expect_refusal 'fixture trust is restricted' "${release[@]}" --features fixture
expect_refusal 'fixture trust is restricted' env CARGO_PROFILE_RELEASE_DEBUG_ASSERTIONS=true "${release[@]}" --features fixture
expect_refusal 'fixture trust is restricted' cargo check --locked --features fixture,rehearsal-feed
for version in 0.1.630 0.2.0 999.0.0 999.0.65536 999.1.1 0.0.1 0.0.1-nightly.20260229.1 0.0.1-nightly.20261220.0 0.1.630-nightly.20261220.1; do
    expect_refusal 'requires EVB_APP_VERSION' env EVB_APP_VERSION="$version" "${private[@]}"
done
for origin in http://127.0.0.1:4443 https://localhost:4443 https://127.0.0.1:0 https://127.0.0.1:4443/path https://127.0.0.1:443@invalid.example; do
    expect_refusal 'EVB_REHEARSAL_ORIGIN must be' env EVB_REHEARSAL_ORIGIN="$origin" "${private[@]}"
done
expect_refusal 'requires EVB_REHEARSAL_CA_DER' env -u EVB_REHEARSAL_CA_DER "${private[@]}"
printf 'not a certificate' > "$EVB_REHEARSAL_CA_DER"
expect_refusal 'invalid EVB_REHEARSAL_CA_DER' "${private[@]}"
