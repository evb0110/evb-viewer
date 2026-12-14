#!/usr/bin/env bash
# Run from repository root AFTER building android/app/src/main/assets.
# ANDROID_SERIAL must identify a fresh, disposable EvbOta* AVD. No production
# keystores, OTA pins, feeds, app credentials or release-upload tools are used.
set -euo pipefail
umask 077
root="$PWD"
source_commit="$(git rev-parse HEAD)"
: "${ANDROID_SERIAL:?Set ANDROID_SERIAL to a disposable EvbOta AVD}"
: "${ANDROID_HOME:?Set ANDROID_HOME to the local build SDK}"
adb="$ANDROID_HOME/platform-tools/adb"
[[ "$ANDROID_SERIAL" == emulator-* ]]
[[ "$("$adb" emu avd name | head -1)" == EvbOta* ]]
[[ "$("$adb" shell getprop ro.kernel.qemu | tr -d '\r')" == 1 ]]
[[ "$("$adb" shell getprop sys.boot_completed | tr -d '\r')" == 1 ]]
if "$adb" shell pm path com.evbviewer.app | grep -q '^package:'; then
    echo 'Refusing to overwrite an existing installation; use a clean disposable AVD.' >&2
    exit 1
fi
[[ "$("$adb" shell settings get global airplane_mode_on | tr -d '\r')" == 1 ]] || {
    echo 'Use a disposable AVD in airplane mode.' >&2
    exit 1
}
mkdir -p "$root/.devkit"
work="$(mktemp -d "$root/.devkit/signed-pair.XXXXXXXX")"
trap 'node -e "require(\"node:fs\").rmSync(process.argv[1],{recursive:true,force:true})" "$work"' EXIT
mkdir -p "$work/android/app" "$work/android/app/src/androidTest/assets" "$work/feed"
cp -R android/{gradlew,settings.gradle,gradle.properties,build.gradle,gradle} "$work/android/"
cp -R android/app/{build.gradle,src} "$work/android/app/"
mkdir "$work/scripts"
cp -R scripts/android "$work/scripts/"
for file in packages public capacitor.config.ts tsconfig.base.json package.json node_modules; do
    ln -s "$root/$file" "$work/$file"
done
# Keep AGP outputs from the disposable build out of the working node_modules.
mkdir "$work/android/capacitor"
cp -R node_modules/@capacitor/android/capacitor/{src,build.gradle,proguard-rules.pro,lint.xml,lint-baseline.xml} "$work/android/capacitor/"
echo "project(':capacitor-android').projectDir = file('capacitor')" >> "$work/android/settings.gradle"
cp scripts/android/qa/SignedPair.kt "$work/android/app/src/androidTest/java/"
unset SENTRY_ANDROID_DSN
QA_PASSWORD="$(openssl rand -hex 20)"
export QA_PASSWORD
keytool -genkeypair -keystore "$work/test.p12" -storetype PKCS12 -storepass:env QA_PASSWORD \
    -keyalg RSA -keysize 2048 -alias qa -dname 'CN=Disposable EVB QA' -validity 2
EVB_ANDROID_SIGNING_CERT_SHA256="$(keytool -exportcert -keystore "$work/test.p12" -storepass:env QA_PASSWORD -alias qa | openssl dgst -sha256 | awk '{print $NF}')"
export EVB_ANDROID_SIGNING_CERT_SHA256
openssl genpkey -algorithm ed25519 -out "$work/test.pem"
EVB_ANDROID_TRUSTED_OTA_KEYS="qa:$(openssl pkey -in "$work/test.pem" -pubout -outform DER | tail -c 32 | openssl base64 -A)"
export EVB_ANDROID_TRUSTED_OTA_KEYS
cat >> "$work/android/app/build.gradle" <<'GRADLE'

android {
    signingConfigs {
        qa {
            storeFile rootProject.file('../test.p12')
            storePassword System.getenv('QA_PASSWORD')
            keyAlias 'qa'
            keyPassword System.getenv('QA_PASSWORD')
        }
    }
    buildTypes.release.signingConfig signingConfigs.qa
    testBuildType 'release'
}
GRADLE
assets="$work/android/app/src/main/assets"
build() {
    export EVB_ANDROID_VERSION_NAME="$1" EVB_ANDROID_VERSION_CODE="$2"
    node -e 'const fs=require("node:fs"), p=process.argv[1]; fs.writeFileSync(p, JSON.stringify({...JSON.parse(fs.readFileSync(p)),version:process.env.EVB_ANDROID_VERSION_NAME}));' "$assets/evb-web-manifest.json"
    shift 2
    (cd "$work/android" && ./gradlew --no-daemon :app:packageRelease "$@")
}
apk="$work/android/app/build/outputs/apk/release/app-release.apk"
runner="$work/android/app/build/outputs/apk/androidTest/release/app-release-androidTest.apk"
install_package=("$adb" install)
if [[ "${EVB_QA_BOOT_DRILL:-0}" == 1 ]]; then
    # Match hosted drill metadata. The embedded APK must boot, but this
    # prerelease must never be a candidate for a production updater.
    build 0.0.0-drill.123456789 1 :app:assembleReleaseAndroidTest
    openssl dgst -sha256 "$apk"
    "$adb" install "$apk"
    "$adb" install "$runner"
    "$adb" shell dumpsys package com.evbviewer.app | grep -E 'version(Code|Name)='
    "$adb" shell am instrument -w -e class com.evbviewer.app.RendererRecoveryTest com.evbviewer.app.test/androidx.test.runner.AndroidJUnitRunner | tee "$work/drill"
    grep -q '^OK (' "$work/drill"
    "$adb" shell pm clear com.evbviewer.app | grep -q '^Success'
    install_package+=(-r)
fi
cp "$assets/public/index.html" "$work/index.html"
python3 - "$assets/public/index.html" <<'PYTHON'
from pathlib import Path
import sys
index = Path(sys.argv[1])
html = index.read_text()
if html.count('</head>') != 1:
    raise SystemExit('Expected exactly one HTML head')
index.write_text(html.replace('</head>', '<meta name="qa-ota" content="0.1.611"></head>'))
PYTHON
build 0.1.611 106110
cp "$apk" "$work/feed/EVB-Viewer-0.1.611-android-arm64.apk"
node --input-type=module - "$work" "$assets" "$source_commit" <<'NODE'
import { createAndroidReleaseArtifacts } from './scripts/release/androidReleaseArtifacts.mjs';
const [work,assets,commitSha] = process.argv.slice(2);
await createAndroidReleaseArtifacts({
    tag: 'v0.1.611', artifactDirectory: work+'/feed', bundle: assets+'/public',
    metadataFile: assets+'/evb-web-manifest.json', blobDirectory: work+'/blobs',
    apkSigningCert: process.env.EVB_ANDROID_SIGNING_CERT_SHA256, apkVersionCode: 106110,
    minShellVersionCode: 106100, keyId: 'qa', privateKeyFile: work+'/test.pem',
    trustedKeys: process.env.EVB_ANDROID_TRUSTED_OTA_KEYS, commitSha,
});
NODE
cp "$work/feed/"*.{apk,json,json.sig,zip} "$work/android/app/src/androidTest/assets/"
# Only the scratch N build receives these constructor dependencies. Fail if
# the injection site changes. No shipped app code, verification, or URL edits.
cp scripts/android/qa/SignedStartup.kt "$work/android/app/src/androidTest/java/"
python3 - "$work" <<'PYTHON'
from pathlib import Path
import hashlib
import shutil
import sys
work = Path(sys.argv[1])
source = work / 'android/app/src'
index = source / 'main/assets/public/index.html'
digest = hashlib.sha256(index.read_bytes()).hexdigest()
shutil.copyfile(work / 'blobs' / (digest + '.gz'), source / 'androidTest/assets/index-delta.bin')
plugin = source / 'main/java/com/evbviewer/app/ota/UpdaterPlugin.kt'
text = plugin.read_text()
anchor = """        val check = UpdateCheck(Ota.store(context), feed, BuildConfig.VERSION_CODE,
            BridgeAbi.VERSION, Ota.webView, ::canTransferInBackground)"""
if text.count(anchor) != 1:
    raise SystemExit('Unexpected UpdaterPlugin dependency site; refusing to patch')
plugin.write_text(text.replace(anchor, """        val inputs = QaStartup.dependencies
        val check = UpdateCheck(Ota.store(context), inputs?.first ?: feed, BuildConfig.VERSION_CODE,
            BridgeAbi.VERSION, Ota.webView, inputs?.second ?: ::canTransferInBackground)""") + """
internal object QaStartup {
    @Volatile var dependencies: Pair<UpdateChannel, () -> Boolean>? = null
}
""")
PYTHON
cp "$work/index.html" "$assets/public/index.html"
build 0.1.610 106100 :app:assembleReleaseAndroidTest
echo "QA source $source_commit; APK SHA-256 (106100 followed by 106110)"
openssl dgst -sha256 "$apk" "$work/feed/EVB-Viewer-0.1.611-android-arm64.apk"
"${install_package[@]}" "$apk"
"${install_package[@]}" "$runner"
"$adb" shell am instrument -w -e class com.evbviewer.app.ota.SignedRollback com.evbviewer.app.test/androidx.test.runner.AndroidJUnitRunner | tee "$work/rollback"
grep -q '^OK (' "$work/rollback"
# Start the independent successful fixture from a clean install. Only the
# just-installed disposable app is reset; no production device is accepted.
"$adb" shell pm clear com.evbviewer.app | grep -q '^Success'
"$adb" shell am instrument -w -e class com.evbviewer.app.ota.SignedStartup com.evbviewer.app.test/androidx.test.runner.AndroidJUnitRunner | tee "$work/startup"
grep -q '^OK (' "$work/startup"
# Keep private state. The next test must start a new app process.
"$adb" shell am force-stop com.evbviewer.app
"$adb" shell am instrument -w -e class com.evbviewer.app.ota.SignedPair com.evbviewer.app.test/androidx.test.runner.AndroidJUnitRunner | tee "$work/result"
grep -q '^OK (' "$work/result"
"$adb" shell am instrument -w -e class com.evbviewer.app.RendererRecoveryTest com.evbviewer.app.test/androidx.test.runner.AndroidJUnitRunner | tee "$work/renderer"
grep -q '^OK (' "$work/renderer"
# The replacement stops the target process, including its instrumentation.
# Check installed bytes and retained private state from the new process instead.
"$adb" shell am instrument -w -e class 'com.evbviewer.app.ota.SignedReplacement#requestUpgrade' com.evbviewer.app.test/androidx.test.runner.AndroidJUnitRunner > "$work/installer" 2>&1 &
installer=$!
python3 - "$adb" <<'PY'
import re, subprocess, sys, time, xml.etree.ElementTree as ET

def shell(*args):
    return subprocess.check_output([sys.argv[1], 'shell', *args], text=True)

def frame():
    shell('uiautomator', 'dump', '/sdcard/evb-ota-qa.xml')
    return ET.fromstring(shell('cat', '/sdcard/evb-ota-qa.xml'))

def tap(node):
    x1,y1,x2,y2 = map(int,re.findall(r'\d+',node.get('bounds')))
    shell('input','tap',str((x1+x2)//2),str((y1+y2)//2))

# Fresh offline AOSP emulator, English UI. Never set AppOps or grant a permission
# through adb. Only tap the expected app-specific system controls.
deadline = time.monotonic()+100
allowed = False
confirmed = False
while time.monotonic() < deadline:
    if 'versionCode=106110 ' in shell('dumpsys','package','com.evbviewer.app'):
        if not (allowed and confirmed):
            raise RuntimeError('Upgrade completed without observing both Android consent steps')
        print('Installed 106110; Settings permission:', allowed, 'Update confirmation:', confirmed)
        break
    nodes = list(frame().iter('node'))
    labels = ' '.join(n.get('text','') for n in nodes)
    if 'EVB Viewer' not in labels:
        time.sleep(1)
        continue
    for n in nodes:
        if n.get('enabled') != 'true':
            continue
        package = n.get('package')
        if (not allowed and package == 'com.android.settings' and 'Allow from this source' in labels
            and n.get('checkable') == 'true' and n.get('checked') == 'false'):
            tap(n)
            time.sleep(1)
            shell('input','keyevent','KEYCODE_BACK')
            allowed = True
            break
        if (allowed and not confirmed and package == 'com.android.packageinstaller'
            and n.get('resource-id') == 'android:id/button1' and n.get('text','').lower() == 'update'):
            tap(n)
            confirmed = True
            break
else:
    raise RuntimeError('No verified package replacement on the disposable AVD')
PY
wait "$installer" || true
"$adb" shell am instrument -w -e class 'com.evbviewer.app.ota.SignedReplacement#verifyPreservation' com.evbviewer.app.test/androidx.test.runner.AndroidJUnitRunner | tee "$work/verification"
grep -q '^OK (' "$work/verification"
