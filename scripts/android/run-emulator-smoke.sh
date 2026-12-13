#!/usr/bin/env bash
set -euo pipefail

if [[ $# -ne 2 || ! -f "$1" || ! -f "$2" ]]; then
  echo "Usage: $0 <debug APK> <debug instrumentation APK>" >&2
  exit 2
fi
apk="$1"
test_apk="$2"
# This entrypoint owns a fresh CI AVD and never touches another running device.
if ! [[ -r /dev/kvm && -w /dev/kvm ]]; then
  echo "Android emulator smoke requires accessible KVM" >&2
  exit 1
fi
avd="evb-ci-${GITHUB_RUN_ID:-$$}-${GITHUB_RUN_ATTEMPT:-1}"
export ANDROID_AVD_HOME
: "${ANDROID_AVD_HOME:=$(mktemp -d)}"
serial=emulator-5580
emu_pid=
cleanup() {
  if [[ -n "$emu_pid" ]]; then
    adb -s "$serial" emu kill >/dev/null 2>&1 || kill "$emu_pid" 2>/dev/null || true
    wait "$emu_pid" 2>/dev/null || true
  fi
}
trap cleanup EXIT
if adb devices | awk -v serial="$serial" '$1==serial {found=1} END {exit !found}'; then
  echo "Refusing to reuse an existing $serial" >&2
  exit 1
fi
printf 'no\n' | avdmanager create avd --name "$avd" --package 'system-images;android-35;default;x86_64'
mkdir -p .tmp/android-e2e
emulator -avd "$avd" -port 5580 -no-window -no-audio -no-snapshot -no-boot-anim -gpu swiftshader_indirect -accel on \
  > .tmp/android-e2e/emulator.log 2>&1 &
emu_pid=$!
deadline=$((SECONDS + 240))
while (( SECONDS < deadline )); do
  if ! kill -0 "$emu_pid" 2>/dev/null; then
    cat .tmp/android-e2e/emulator.log >&2
    exit 1
  fi
  if [[ "$(adb -s "$serial" shell getprop sys.boot_completed 2>/dev/null | tr -d '\r')" == 1 ]]; then
    break
  fi
  sleep 3
done
if [[ "$(adb -s "$serial" shell getprop sys.boot_completed 2>/dev/null | tr -d '\r')" != 1 ]]; then
  echo "Android emulator did not boot within 240 seconds" >&2
  exit 1
fi
if adb -s "$serial" shell pm list packages com.google.android.gms | tr -d '\r' | grep -qx 'package:com.google.android.gms'; then
  echo "AOSP gate must run without Google Play Services" >&2
  exit 1
fi
adb -s "$serial" shell dumpsys webviewupdate > .tmp/android-e2e/webview.txt
shasum -a 256 "$apk" > .tmp/android-e2e/apk-sha256.txt
adb -s "$serial" logcat -c
adb -s "$serial" install "$apk"
adb -s "$serial" install "$test_apk"
adb -s "$serial" shell am start -W -n com.evbviewer.app/.MainActivity
EVB_ANDROID_SERIAL=$serial node tests/integration/android/shellSmoke.mjs || {
  adb -s "$serial" logcat -d > .tmp/android-e2e/logcat.txt
  exit 1
}
health_deadline=$((SECONDS + 60))
while true; do
  adb -s "$serial" logcat -d -s EvbShell:I > .tmp/android-e2e/health.txt
  if grep -q 'markBundleHealthy' .tmp/android-e2e/health.txt; then
    break
  fi
  if (( SECONDS >= health_deadline )); then
    adb -s "$serial" logcat -d > .tmp/android-e2e/logcat.txt
    echo 'Android workspace did not complete its WASM-backed boot health handshake' >&2
    exit 1
  fi
  sleep 2
done

if ! timeout 180 adb -s "$serial" shell am instrument -w \
  com.evbviewer.app.test/androidx.test.runner.AndroidJUnitRunner \
  | tr -d '\r' | tee .tmp/android-e2e/instrumentation.txt \
  || ! grep -Eq '^OK \([1-9][0-9]* tests?\)$' .tmp/android-e2e/instrumentation.txt; then
  adb -s "$serial" logcat -d > .tmp/android-e2e/logcat.txt
  exit 1
fi
