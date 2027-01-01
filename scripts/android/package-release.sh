#!/usr/bin/env bash
# Signs the finished APK of build_android and makes the web update from it.
set -euo pipefail
umask 077

unsigned="${1:?Missing unsigned APK}"
: "${UNSIGNED_SHA256:?Missing SHA-256 of the built APK}"
: "${TAG:?Missing release tag}"
: "${EVB_RELEASE_TARGET_SHA:?Missing exact release commit}"
: "${GITHUB_OUTPUT:?Missing release output path}"
: "${RUNNER_TEMP:?Expected an isolated release runner}"
[[ "$(git rev-parse HEAD)" == "$EVB_RELEASE_TARGET_SHA" ]]
version="${TAG#v}"
config="$(TSX_TSCONFIG_PATH=tsconfig.base.json node --import tsx scripts/android/releaseConfig.ts)"
read -r package_id EVB_ANDROID_VERSION_CODE EVB_ANDROID_SIGNING_CERT_SHA256 <<<"$config"
export EVB_ANDROID_VERSION_CODE EVB_ANDROID_SIGNING_CERT_SHA256
directory="$(mktemp -d "$RUNNER_TEMP/evb-android-signing.XXXXXX")"
trap 'rm -rf "$directory"' EXIT
keystore="$directory/android.p12"
EVB_ANDROID_OTA_PRIVATE_KEY_FILE="$directory/ota.pem"

: "${ANDROID_KEYSTORE_BASE64:?Missing Android release keystore}"
: "${ANDROID_KEYSTORE_PASSWORD:?Missing Android release keystore password}"
: "${ANDROID_KEY_ALIAS:?Missing Android release key alias}"
: "${ANDROID_KEY_PASSWORD:?Missing Android release key password}"
: "${ANDROID_OTA_SIGNING_KEY:?Missing Android release OTA key}"
: "${EVB_ANDROID_TRUSTED_OTA_KEYS:?Missing Android release OTA trust pins}"
: "${EVB_ANDROID_OTA_KEY_ID:?Missing Android release OTA signing key ID}"
: "${EVB_ANDROID_MIN_SHELL_VERSION_CODE:?Missing compatible installed-shell floor}"
printf '%s' "$ANDROID_KEYSTORE_BASE64" | base64 --decode > "$keystore"
printf '%s\n' "$ANDROID_OTA_SIGNING_KEY" > "$EVB_ANDROID_OTA_PRIVATE_KEY_FILE"
# Do not pass the raw keys to the tools below.
unset ANDROID_KEYSTORE_BASE64 ANDROID_OTA_SIGNING_KEY

mkdir -p release-android
apk="release-android/EVB-Viewer-${version}-android-arm64.apk"
echo "$UNSIGNED_SHA256  $unsigned" | sha256sum --check --strict -
apksigner sign --ks "$keystore" --ks-key-alias "$ANDROID_KEY_ALIAS" \
  --ks-pass env:ANDROID_KEYSTORE_PASSWORD --key-pass env:ANDROID_KEY_PASSWORD \
  --v1-signing-enabled false --v2-signing-enabled true --v3-signing-enabled true --v4-signing-enabled false \
  --out "$apk" "$unsigned"
# The signed APK and the web update both come from the one checked file.
unzip -q "$unsigned" 'assets/public/*' assets/evb-web-manifest.json -d "$directory/web"
export EVB_ANDROID_WEB_PUBLIC="$directory/web/assets/public" EVB_ANDROID_WEB_META="$directory/web/assets/evb-web-manifest.json"
receipt="$(apksigner verify --min-sdk-version 24 --print-certs --verbose "$apk")"
grep -Fxq 'Verified using v2 scheme (APK Signature Scheme v2): true' <<<"$receipt"
grep -Fxq 'Verified using v3 scheme (APK Signature Scheme v3): true' <<<"$receipt"
grep -Fxq 'Number of signers: 1' <<<"$receipt"
grep -Fxq "Signer #1 certificate SHA-256 digest: $EVB_ANDROID_SIGNING_CERT_SHA256" <<<"$receipt"
badging="$(aapt2 dump badging "$apk")"
grep -Fq "package: name='$package_id' versionCode='$EVB_ANDROID_VERSION_CODE' versionName='$version'" <<<"$badging"
native_code="$(grep '^native-code:' <<<"$badging" || true)"
if [[ "$native_code" != "native-code: 'arm64-v8a'" ]]; then
  printf 'Unexpected Android native ABIs: %s\n' "$native_code" >&2
  exit 1
fi
# build_android checked the contents against its WASM. Signing rewrites the archive.
zipalign -c -P 16 4 "$apk"
EVB_ANDROID_OTA_PRIVATE_KEY_FILE="$EVB_ANDROID_OTA_PRIVATE_KEY_FILE" \
  node scripts/release/androidReleaseArtifacts.mjs create "$TAG" release-android
node scripts/release/androidReleaseArtifacts.mjs verify "$TAG" release-android

printf 'certificate=%s\ntrusted_keys=%s\n' "$EVB_ANDROID_SIGNING_CERT_SHA256" "$EVB_ANDROID_TRUSTED_OTA_KEYS" >> "$GITHUB_OUTPUT"
