#!/usr/bin/env bash
set -euo pipefail
umask 077

# Fail before invoking git, Node, Gradle or keytool if a reusable setup step
# or a parent environment ever leaks a live signing input into a test run.
if [[ "${DRILL:-false}" == true ]]; then
  for name in ANDROID_KEYSTORE_BASE64 ANDROID_KEYSTORE_PASSWORD ANDROID_KEY_ALIAS ANDROID_KEY_PASSWORD ANDROID_OTA_SIGNING_KEY EVB_ANDROID_OTA_PRIVATE_KEY_FILE EVB_ANDROID_TRUSTED_OTA_KEYS EVB_ANDROID_OTA_KEY_ID EVB_ANDROID_MIN_SHELL_VERSION_CODE EVB_ANDROID_SIGNING_CERT_SHA256 EXPECTED_ANDROID_CERT; do
    if [[ -n "${!name:-}" ]]; then
      echo 'Refusing a drill with inherited Android signing configuration.' >&2
      exit 1
    fi
  done
fi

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

if [[ "${DRILL:-false}" == true ]]; then
  export ANDROID_KEYSTORE_PASSWORD=android ANDROID_KEY_PASSWORD=android ANDROID_KEY_ALIAS=evb-android-drill
  keytool -genkeypair -alias "$ANDROID_KEY_ALIAS" -keyalg RSA -keysize 2048 -validity 1 \
    -dname CN=EVB-Android-Drill -keystore "$keystore" -storetype PKCS12 \
    -storepass:env ANDROID_KEYSTORE_PASSWORD -keypass:env ANDROID_KEY_PASSWORD -noprompt
  keytool -exportcert -alias "$ANDROID_KEY_ALIAS" -keystore "$keystore" \
    -storepass:env ANDROID_KEYSTORE_PASSWORD -file "$directory/drill.cer"
  EVB_ANDROID_SIGNING_CERT_SHA256="$(sha256sum "$directory/drill.cer" | cut -d ' ' -f 1)"
  EVB_ANDROID_TRUSTED_OTA_KEYS="$(node --input-type=module - "$EVB_ANDROID_OTA_PRIVATE_KEY_FILE" <<'NODE'
import { generateKeyPairSync } from 'node:crypto';
import { writeFileSync } from 'node:fs';
const { privateKey, publicKey } = generateKeyPairSync('ed25519');
writeFileSync(process.argv[2], privateKey.export({ type: 'pkcs8', format: 'pem' }), { mode: 0o600, flag: 'wx' });
process.stdout.write('drill:' + publicKey.export({ type: 'spki', format: 'der' }).subarray(-32).toString('base64'));
NODE
)"
  export EVB_ANDROID_TRUSTED_OTA_KEYS EVB_ANDROID_OTA_KEY_ID=drill
  export EVB_ANDROID_MIN_SHELL_VERSION_CODE=1
else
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
  # Do not pass the raw keys into the web build or Gradle process tree.
  unset ANDROID_KEYSTORE_BASE64 ANDROID_OTA_SIGNING_KEY
fi

export EVB_ANDROID_VERSION_NAME="$version" EVB_APP_VERSION="$version"
export EVB_ANDROID_WEB_BLOBS="$PWD/.tmp/android-release-blobs"
node scripts/build-android-web.mjs --consume-wasm-transfer
./android/gradlew -p android -PevbChannel="$EVB_RELEASE_CHANNEL" :app:testReleaseUnitTest :app:assembleRelease
mkdir -p release-android
unsigned=android/app/build/outputs/apk/release/app-release-unsigned.apk
apk="release-android/EVB-Viewer-${version}-android-arm64.apk"
apksigner sign --ks "$keystore" --ks-key-alias "$ANDROID_KEY_ALIAS" \
  --ks-pass env:ANDROID_KEYSTORE_PASSWORD --key-pass env:ANDROID_KEY_PASSWORD \
  --v1-signing-enabled false --v2-signing-enabled true --v3-signing-enabled true --v4-signing-enabled false \
  --out "$apk" "$unsigned"
receipt="$(apksigner verify --min-sdk-version 24 --print-certs --verbose "$apk")"
grep -Fxq 'Verified using v2 scheme (APK Signature Scheme v2): true' <<<"$receipt"
grep -Fxq 'Verified using v3 scheme (APK Signature Scheme v3): true' <<<"$receipt"
grep -Fxq 'Number of signers: 1' <<<"$receipt"
grep -Fxq "Signer #1 certificate SHA-256 digest: $EVB_ANDROID_SIGNING_CERT_SHA256" <<<"$receipt"
badging="$(aapt2 dump badging "$apk")"
grep -Fq "package: name='$package_id' versionCode='$EVB_ANDROID_VERSION_CODE' versionName='$version'" <<<"$badging"
# A Java/Kotlin + WebAssembly APK has no native-code line. If an AAR
# brings JNI libraries, the package must contain only the supported ABI.
native_code="$(grep '^native-code:' <<<"$badging" || true)"
if [[ -n "$native_code" && "$native_code" != "native-code: 'arm64-v8a'" ]]; then
  printf 'Unexpected Android native ABIs: %s\n' "$native_code" >&2
  exit 1
fi
node scripts/android/assertAndroidBundle.mjs "$apk"
EVB_ANDROID_OTA_PRIVATE_KEY_FILE="$EVB_ANDROID_OTA_PRIVATE_KEY_FILE" \
  node scripts/release/androidReleaseArtifacts.mjs create "$TAG" release-android
node scripts/release/androidReleaseArtifacts.mjs verify "$TAG" release-android

node --input-type=module -e '
  import {writeFileSync} from "node:fs";
  writeFileSync("release-android/shared-build-binding-android-arm64.json", JSON.stringify({
    platform:"android", arch:"arm64", sha256:process.env.EVB_WASM_ARCHIVE_SHA256, attempt:process.env.EVB_WASM_PRODUCER_ATTEMPT
  }) + "\n");
'
printf 'certificate=%s\ntrusted_keys=%s\n' "$EVB_ANDROID_SIGNING_CERT_SHA256" "$EVB_ANDROID_TRUSTED_OTA_KEYS" >> "$GITHUB_OUTPUT"
