#!/usr/bin/env bash
# Four offline, same-package, disposable-signature releases. Run from the
# repository root. Never ship these builds or run on a shared/user device.
set -euo pipefail
umask 077
mode="${1:-}"
if [[ "$#" != 1 || ! "$mode" =~ ^--(compile-only|build-only|run|run-x64-supplement)$ ]]; then
    echo 'Usage: bash scripts/android/qaChannelSwitch.sh --compile-only|--build-only|--run|--run-x64-supplement' >&2
    exit 2
fi
root="$(git rev-parse --show-toplevel)"
[[ "$PWD" == "$root" ]]
current="$(git rev-parse HEAD)"
historical=706125a723638b6e6fa104b57d1878177672d68f
git cat-file -e "$historical^{commit}"
: "${ANDROID_HOME:?Set ANDROID_HOME to an SDK 36 installation}"
: "${JAVA_HOME:?Set JAVA_HOME to JDK 21}"
# Never admit a production Android identity or its inherited key material to
# this private test-only package tree. Do not log values or host environment.
for name in ANDROID_KEYSTORE_BASE64 ANDROID_KEYSTORE_PASSWORD ANDROID_KEY_ALIAS ANDROID_KEY_PASSWORD ANDROID_OTA_SIGNING_KEY EVB_ANDROID_OTA_PRIVATE_KEY_FILE; do
    if [[ -n "${!name:-}" ]]; then
        echo 'Unexpected Android signing inputs in disposable QA environment' >&2
        exit 1
    fi
done
adb="$ANDROID_HOME/platform-tools/adb"
expectedAbi=arm64-v8a
if [[ "$mode" == --run-x64-supplement ]]; then
    expectedAbi=x86_64
    echo 'Supplemental x86_64 Android 36 test only; not an ARM64 device result.'
fi
device() { "$adb" -s "$ANDROID_SERIAL" "$@"; }
guard() {
    [[ ${ANDROID_SERIAL:-} =~ ^emulator-[0-9]+$ ]]
    [[ "$(device emu avd name | sed -n '1p' | tr -d '\r')" == EvbOtaNightly* ]]
    [[ "$(device shell getprop ro.kernel.qemu | tr -d '\r')" == 1 ]]
    [[ "$(device shell getprop sys.boot_completed | tr -d '\r')" == 1 ]]
    [[ "$(device shell getprop ro.product.cpu.abi | tr -d '\r')" == "$expectedAbi" ]]
    [[ "$(device shell getprop ro.build.version.sdk | tr -d '\r')" == 36 ]]
    [[ "$(device shell settings get global airplane_mode_on | tr -d '\r')" == 1 ]]
    [[ "$(device shell settings get global wifi_on | tr -d '\r')" == 0 ]]
}
fresh() {
    guard
    local packages
    packages="$(device shell pm list packages com.evbviewer.app)"
    [[ -z "$packages" ]] || { echo 'Refusing to overwrite any pre-existing EVB installation or runner.' >&2; exit 1; }
}
if [[ "$mode" == --run || "$mode" == --run-x64-supplement ]]; then
    fresh
    echo "Verified isolated Android API 36 emulator ($expectedAbi), airplane mode enabled and Wi-Fi disabled"
fi
if [[ "$mode" != --compile-only ]]; then
    : "${EVB_QA_605_ZIP:?Set EVB_QA_605_ZIP to the official .605 Android web ZIP}"
    [[ -f "$EVB_QA_605_ZIP" && -f android/app/src/main/assets/public/index.html ]]
fi

mkdir -p "$root/.devkit"
work="$(mktemp -d "$root/.devkit/channel-switch.XXXXXXXX")"
trap 'node -e "require(\"node:fs\").rmSync(process.argv[1],{recursive:true,force:true})" "$work"' EXIT
mkdir "$work/feed"
unset SENTRY_ANDROID_DSN EVB_RELEASE_CHANNEL EVB_ANDROID_CHANNEL
# Never read or import production release keys. Both app updates and
# androidTest runners are signed only by this two-day disposable identity.
QA_PASSWORD="$(node -p 'require("node:crypto").randomBytes(24).toString("hex")')"
export QA_PASSWORD
"$JAVA_HOME/bin/keytool" -genkeypair -keystore "$work/qa.p12" -storetype PKCS12 -storepass:env QA_PASSWORD \
    -keyalg RSA -keysize 2048 -alias qa -dname 'CN=Disposable EVB Channel QA' -validity 2
EVB_ANDROID_SIGNING_CERT_SHA256="$("$JAVA_HOME/bin/keytool" -exportcert -keystore "$work/qa.p12" \
    -storepass:env QA_PASSWORD -alias qa | openssl dgst -sha256 | awk '{print $NF}')"
export EVB_ANDROID_SIGNING_CERT_SHA256
EVB_ANDROID_TRUSTED_OTA_KEYS="$(node --input-type=module - "$work" <<'NODE'
import { generateKeyPairSync } from 'node:crypto';
import { writeFileSync } from 'node:fs';
const { privateKey, publicKey } = generateKeyPairSync('ed25519');
writeFileSync(process.argv[2] + '/qa.pem', privateKey.export({type:'pkcs8',format:'pem'}), {mode:0o600});
console.log('qa:' + publicKey.export({type:'spki',format:'der'}).subarray(-32).toString('base64'));
NODE
)"
export EVB_ANDROID_TRUSTED_OTA_KEYS

# Archive only committed source. Gradle outputs and the fixture transport
# injection live outside the source tree and its installed Capacitor package.
prepare() {
    local project="$1" commit="$2" test="$3"
    mkdir -p "$project"
    git archive "$commit" android/gradlew android/settings.gradle android/gradle.properties android/build.gradle \
        android/gradle android/app/build.gradle android/app/src scripts/android packages public/app-icon-192.png \
        capacitor.config.ts package.json tsconfig.base.json | tar -x -C "$project"
    ln -s "$root/node_modules" "$project/node_modules"
    mkdir -p "$project/android/capacitor" "$project/android/app/src/androidTest/assets"
    cp -R node_modules/@capacitor/android/capacitor/{src,build.gradle,proguard-rules.pro,lint.xml,lint-baseline.xml} "$project/android/capacitor/"
    echo "project(':capacitor-android').projectDir = file('capacitor')" >> "$project/android/settings.gradle"
    cp "scripts/android/qa/$test.kt" "$project/android/app/src/androidTest/java/"
    cat >> "$project/android/app/build.gradle" <<'GRADLE'

android {
    signingConfigs {
        qa {
            storeFile rootProject.file('../../qa.p12')
            storePassword System.getenv('QA_PASSWORD')
            keyAlias 'qa'
            keyPassword System.getenv('QA_PASSWORD')
        }
    }
    buildTypes.release.signingConfig signingConfigs.qa
    testBuildType 'release'
}
GRADLE
}
prepare "$work/old" "$historical" HistoricalStable
prepare "$work/new" "$current" ChannelSwitch
git archive "$current" native public/fonts/annotation | tar -x -C "$work/new"
if [[ "$expectedAbi" == x86_64 ]]; then
    # Change only the archived disposable fixture, never the release build.
    echo "android.buildTypes.release.ndk.abiFilters.with { clear(); add('x86_64') }" >> "$work/new/android/app/build.gradle"
fi

python3 - "$work/new/android/app/src/main/java/com/evbviewer/app/ota/UpdaterPlugin.kt" <<'PY'
from pathlib import Path
import sys
source = Path(sys.argv[1])
text = source.read_text()
for name, count in (('track', 1), ('selection.track', 2)):
    original = f'ReleaseFeed(context, Ota.verifier, track = {name})'
    if text.count(original) != count:
        raise SystemExit('QA transport injection point changed; refusing to patch')
    text = text.replace(original, f'(QaChannelSwitch.source({name}) ?: {original})')
source.write_text(text + '''
internal object QaChannelSwitch {
    @Volatile var source: (UpdateTrack) -> UpdateChannel? = { null }
}
''')
PY
gradle() {
    local project="$1"
    shift
    (cd "$project/android" && ./gradlew --no-daemon --console=plain "$@")
}
if [[ "$mode" == --compile-only ]]; then
    gradle "$work/old" :app:compileReleaseAndroidTestKotlin
    gradle "$work/new" :app:compileReleaseAndroidTestKotlin
    echo 'Compiled only. No app packaged or installed.'
    exit 0
fi
oldAssets="$work/old/android/app/src/main/assets"
newAssets="$work/new/android/app/src/main/assets"
python3 - "$EVB_QA_605_ZIP" "$oldAssets" <<'PY'
from hashlib import sha256
from pathlib import Path
from zipfile import ZipFile
import sys
source = Path(sys.argv[1])
dest = Path(sys.argv[2]) / "public"
if sha256(source.read_bytes()).hexdigest() != '4f8f454b7dd23d9cda11d44533fb6b4dab5107e33b2dc7d60e5bb68bf44be586':
    raise SystemExit('Not the verified v0.1.605 Android web ZIP')
with ZipFile(source) as archive:
    if "index.html" not in archive.namelist():
        raise SystemExit('Missing .605 index')
    archive.extractall(dest)
PY
cp -R android/app/src/main/assets/public "$newAssets/public"
node --input-type=module <<'NODE'
import { readFileSync } from 'node:fs';
const web = JSON.parse(readFileSync('android/app/src/main/assets/evb-web-manifest.json', 'utf8'));
if (web.version !== '0.1.606' || web.bridgeAbi !== 7) throw Error('Build the current Android workspace with EVB_APP_VERSION=0.1.606 first');
NODE

build() {
    local project="$1" version="$2" code="$3" channel="$4" abi="$5"
    local assets="$project/android/app/src/main/assets"
    export EVB_ANDROID_VERSION_NAME="$version" EVB_ANDROID_VERSION_CODE="$code"
    (cd "$project" && TSX_TSCONFIG_PATH=tsconfig.base.json node --import tsx --input-type=module - "$abi" <<'NODE'
import { writeFileSync } from 'node:fs';
import { emitBridgeContract } from './scripts/android/emitBridgeContract.ts';
const {bridgeAbi, minWebViewMajor, storageSchema} = JSON.parse(emitBridgeContract());
if (bridgeAbi !== Number(process.argv[2])) throw Error('Unexpected Android bridge ABI');
writeFileSync('android/app/src/main/assets/evb-web-manifest.json', JSON.stringify({
    version: process.env.EVB_ANDROID_VERSION_NAME, bridgeAbi, minWebViewMajor, storageSchema, entry:'index.html',
}));
NODE
    )
    gradle "$project" "-PevbChannel=$channel" :app:packageRelease
    local apk="$work/feed/EVB-Viewer-$version-android-arm64.apk"
    cp "$project/android/app/build/outputs/apk/release/app-release.apk" "$apk"
    if [[ "$abi" == 7 ]]; then
        node --input-type=module - "$work" "$assets" "$current" "$channel" <<'NODE'
import { createAndroidReleaseArtifacts } from './scripts/release/androidReleaseArtifacts.mjs';
const [work, assets, commitSha, channel] = process.argv.slice(2);
await createAndroidReleaseArtifacts({
    tag: 'v' + process.env.EVB_ANDROID_VERSION_NAME, channel, artifactDirectory: work + '/feed',
    bundle: assets + '/public', metadataFile: assets + '/evb-web-manifest.json', blobDirectory: work + '/blobs',
    apkSigningCert: process.env.EVB_ANDROID_SIGNING_CERT_SHA256, apkVersionCode: Number(process.env.EVB_ANDROID_VERSION_CODE),
    minShellVersionCode: 106050, keyId:'qa', privateKeyFile:work + '/qa.pem',
    trustedKeys:process.env.EVB_ANDROID_TRUSTED_OTA_KEYS, commitSha,
});
NODE
    fi
}

# The three ABI 7 fixtures intentionally share the candidate web payload.
# Their embedded/native release metadata, signed manifests and APKs differ.
echo "Historical .605 $historical; channel-aware candidate $current"
build "$work/new" 0.1.606 106060 stable 7
build "$work/new" 0.1.607-nightly.20261215.1 106061 nightly 7
build "$work/new" 0.1.607 106070 stable 7
cp "$work/feed/"*.{apk,json.sig} "$work/new/android/app/src/androidTest/assets/"
cp "$work/feed/"*web-manifest.json "$work/new/android/app/src/androidTest/assets/"
cp "$work/feed/"EVB-Viewer-0.1.606-android-{arm64.apk,web-manifest.json,web-manifest.json.sig} "$work/old/android/app/src/androidTest/assets/"
gradle "$work/new" :app:assembleReleaseAndroidTest
build "$work/old" 0.1.605 106050 stable 5
gradle "$work/old" :app:assembleReleaseAndroidTest
runner=android/app/build/outputs/apk/androidTest/release/app-release-androidTest.apk
# Check the exact native payload in each disposable package.
fixtures=("$work/feed/"*.apk "$work/old/$runner" "$work/new/$runner")
[[ ${#fixtures[@]} == 6 ]]
for package in "${fixtures[@]}"; do
    receipt="$("$ANDROID_HOME/build-tools/36.0.0/apksigner" verify --print-certs --verbose "$package")"
    grep -Fxq 'Number of signers: 1' <<<"$receipt"
    grep -Fxq "Signer #1 certificate SHA-256 digest: $EVB_ANDROID_SIGNING_CERT_SHA256" <<<"$receipt"
    openssl dgst -sha256 "$package"
done
python3 - "$expectedAbi" "${fixtures[@]}" <<'PY'
import sys
from zipfile import ZipFile
for apk in sys.argv[2:]:
    with ZipFile(apk) as package:
        names = package.namelist()
        libraries = [n for n in names if n.startswith("lib/") or n.lower().endswith(".so")]
        expected = [] if "androidTest" in apk or "0.1.605-" in apk else [f"lib/{sys.argv[1]}/libevb_engine.so"]
        if ("classes.dex" not in names or "AndroidManifest.xml" not in names or len(names) != len(set(names))
                or libraries != expected):
            raise SystemExit("Unexpected fixture contents or engine ABI")
print("Verified all four APKs and both test runners: one disposable signer, expected engine ABIs.")
PY
if [[ "$mode" == --build-only ]]; then
    echo 'Fixture packages signed and built. No installation or consent exercised.'
    exit 0
fi

fresh
device install "$work/feed/EVB-Viewer-0.1.605-android-arm64.apk"
device install -t "$work/old/$runner"
component=com.evbviewer.app.test/androidx.test.runner.AndroidJUnitRunner
replace() {
    local method="$1" code="$2" step="$3"
    guard
    local log="$work/installer-$code.log" nonce
    local -a runnerArgs=(-w -r) proofArgs=("$adb" "$code" "$step")
    if [[ "$step" == permission ]]; then
        nonce="$(openssl rand -hex 16)"
        runnerArgs+=(-e evbConsentNonce "$nonce")
        proofArgs+=(--activity-witness "$log" --witness-nonce "$nonce")
    fi
    (set -o noclobber; : > "$log")
    device shell am instrument "${runnerArgs[@]}" -e class "com.evbviewer.app.ota.$method" "$component" >>"$log" 2>&1 &
    local pid=$!
    if ! python3 -B scripts/android/qa/channelConsent.py "${proofArgs[@]}"; then
        cat "$log" >&2
        return 1
    fi
    # The package replacement itself ends the instrumentation process.
    wait "$pid" || true
    echo "Confirmed Android installation of $code; next process must verify retained data"
}
replace 'HistoricalStable#requestUpgrade' 106060 permission
guard
device install -r -t "$work/new/$runner"
replace 'ChannelSwitch#installNightly' 106061 update
replace 'ChannelSwitch#returnToNewerStable' 106070 update
guard
device shell am instrument -w -e class 'com.evbviewer.app.ota.ChannelSwitch#verifyReturnedStable' "$component" | tee "$work/final.log"
grep -q '^OK (1 test)' "$work/final.log"
echo 'Verified .605 → channel-aware Stable → Nightly → newer Stable with private data intact.'
