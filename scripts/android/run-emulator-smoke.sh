#!/usr/bin/env bash
set -euo pipefail

channel=false
if [[ $# -eq 2 && "$1" == --channel-switch ]]; then
  # Supplemental API 36 case on a disposable hosted VM. This never
  # substitutes for the API 35 smoke or for a signed ARM64 rollout drill.
  channel=true
  [[ "${GITHUB_ACTIONS:-}" == true && "${RUNNER_ENVIRONMENT:-}" == github-hosted &&
     "$(uname -s)" == Linux && "$(uname -m)" == x86_64 ]]
  [[ "${GITHUB_RUN_ID:-}" =~ ^[0-9]+$ && "${GITHUB_RUN_ATTEMPT:-}" =~ ^[0-9]+$ ]]
  [[ "$PWD" == "$(git rev-parse --show-toplevel)" && "$(git rev-parse HEAD)" == "${GITHUB_SHA:-}" ]]
  git merge-base --is-ancestor 706125a723638b6e6fa104b57d1878177672d68f HEAD
  [[ -f "$2" && ! -L "$2" ]]
  EVB_QA_605_ZIP="$(realpath "$2")"
  export EVB_QA_605_ZIP
  expected=4f8f454b7dd23d9cda11d44533fb6b4dab5107e33b2dc7d60e5bb68bf44be586
  [[ "$(sha256sum < "$EVB_QA_605_ZIP" | cut -d' ' -f1)" == "$expected" ]]
  umask 077
elif [[ $# -ne 2 || ! -f "$1" || ! -f "$2" ]]; then
  echo "Usage: $0 <debug APK> <debug instrumentation APK> | --channel-switch <.605 web ZIP>" >&2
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
owned_avd_home=""
export ANDROID_AVD_HOME
if [[ -z "${ANDROID_AVD_HOME:-}" ]]; then
  ANDROID_AVD_HOME="$(mktemp -d)"
  owned_avd_home="$ANDROID_AVD_HOME"
fi
port="${EVB_ANDROID_EMULATOR_PORT:-5580}"
image='system-images;android-35;default;x86_64'
if [[ "$channel" == true ]]; then
  avd="EvbOtaNightlyX64-${GITHUB_RUN_ID}-${GITHUB_RUN_ATTEMPT}"
  ANDROID_AVD_HOME="$(mktemp -d "${RUNNER_TEMP:?}/evb-channel-avd.XXXXXXXX")"
  port=5586
  image='system-images;android-36;default;x86_64'
  listed="$(adb devices)"
  if awk 'NR > 1 && NF { found=1 } END { exit !found }' <<< "$listed"; then
    echo 'Refusing a hosted fixture with an existing ADB device' >&2
    exit 1
  fi
elif [[ "$port" == auto ]]; then
  selected_port=""
  listed_devices="$(adb devices)"
  for candidate in 5580 5582 5584 5586 5588 5590 5592 5594 5596 5598; do
    if ! awk -v serial="emulator-$candidate" '$1==serial {found=1} END {exit !found}' <<< "$listed_devices"; then
      selected_port="$candidate"
      break
    fi
  done
  if [[ -z "$selected_port" ]]; then
    echo 'No free Android emulator port in 5580-5598' >&2
    exit 1
  fi
  port="$selected_port"
elif ! [[ "$port" =~ ^[0-9]+$ ]] || (( port < 5554 || port > 5682 || port % 2 != 0 )); then
  echo "Invalid EVB_ANDROID_EMULATOR_PORT: $port (expected even port 5554-5682 or 'auto')" >&2
  exit 2
fi
serial="emulator-$port"
owned() {
  [[ "$channel" == false || "$(adb -s "$serial" emu avd name | sed -n '1p' | tr -d '\r')" == "$avd" ]]
}
emu_pid=
cleanup() {
  if [[ -n "$emu_pid" ]]; then
    if ! owned || ! adb -s "$serial" emu kill >/dev/null 2>&1; then
      kill "$emu_pid" 2>/dev/null || true
    fi
    wait "$emu_pid" 2>/dev/null || true
  fi
  if [[ -n "$owned_avd_home" ]]; then
    rm -rf -- "$owned_avd_home"
  fi
}
trap cleanup EXIT
if adb devices | awk -v serial="$serial" '$1==serial {found=1} END {exit !found}'; then
  echo "Refusing to reuse an existing $serial" >&2
  exit 1
fi
printf 'no\n' | avdmanager create avd --name "$avd" --package "$image"
mkdir -p .tmp/android-e2e
emulator -avd "$avd" -port "$port" -no-window -no-audio -no-snapshot -no-boot-anim -gpu swiftshader_indirect -accel on \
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
owned
if adb -s "$serial" shell pm list packages com.google.android.gms | tr -d '\r' | grep -qx 'package:com.google.android.gms'; then
  echo "AOSP gate must run without Google Play Services" >&2
  exit 1
fi
adb -s "$serial" shell dumpsys webviewupdate > .tmp/android-e2e/webview.txt
if [[ "$channel" == true ]]; then
  export ANDROID_SERIAL="$serial"
  device() { adb -s "$serial" "$@"; }
  prop() { device shell getprop "$1" | tr -d '\r'; }
  locale="$(prop persist.sys.locale)"
  if [[ -z "$locale" ]]; then locale="$(prop ro.product.locale)"; fi
  [[ "$locale" == en-US || "$locale" == en_US ]]
  [[ "$(prop ro.kernel.qemu)" == 1 && "$(prop ro.build.version.sdk)" == 36 && "$(prop ro.product.cpu.abi)" == x86_64 ]]
  device shell cmd connectivity airplane-mode enable
  device shell svc wifi disable
  deadline=$((SECONDS + 25))
  until [[ "$(device shell settings get global airplane_mode_on | tr -d '\r')" == 1 &&
           "$(device shell settings get global wifi_on | tr -d '\r')" == 0 ]]; do
    if (( SECONDS >= deadline )); then
      echo 'Disposable AVD did not go offline' >&2
      exit 1
    fi
  done
  device shell input keyevent KEYCODE_WAKEUP
  device shell wm dismiss-keyguard
  # The instrumented case independently requires offline state, a fresh
  # installation, exact API and ABI, plus the expected JNI libraries in candidate APKs.
  printf 'Supplemental x86_64, not ARM64: commit=%s guest=%s build=%s locale=%s zip=%s\n' \
    "$GITHUB_SHA" "$image" "$(prop ro.build.fingerprint)" "$locale" "$expected"
  bash scripts/android/qaChannelSwitch.sh --run-x64-supplement
  exit 0
fi
shasum -a 256 "$apk" > .tmp/android-e2e/apk-sha256.txt
adb -s "$serial" logcat -c
adb -s "$serial" install "$apk"
adb -s "$serial" install "$test_apk"
# On a cold AOSP API 35 boot, SystemUI's ThemeOverlayController fabricates and
# enables its initial dynamic-color overlays a few seconds after sys.boot_completed=1,
# broadcasting CONFIG_ASSETS_PATHS and relaunching any running Activity (destroying
# its WebView mid-smoke). Wait for those overlays before launching MainActivity.
overlay_deadline=$((SECONDS + 30))
overlays_ready=0
overlays=""
while (( SECONDS < overlay_deadline )); do
  if overlays="$(adb -s "$serial" shell cmd overlay list android 2>&1 | tr -d '\r')" \
    && grep -Eq '^[[:space:]]*\[x\] com\.android\.systemui:neutral$' <<< "$overlays" \
    && grep -Eq '^[[:space:]]*\[x\] com\.android\.systemui:accent$' <<< "$overlays" \
    && grep -Eq '^[[:space:]]*\[x\] com\.android\.systemui:dynamic$' <<< "$overlays"; then
    overlays_ready=1
    break
  fi
  sleep 1
done
if (( ! overlays_ready )); then
  adb -s "$serial" logcat -d > .tmp/android-e2e/logcat.txt
  echo "Timed out waiting for cold-boot SystemUI theme overlays" >&2
  printf '%s\n' "$overlays" >&2
  exit 1
fi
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

# Every engine job has its own limit. This one ends only a runner that stands still.
if ! timeout 420 adb -s "$serial" shell am instrument -w \
  com.evbviewer.app.test/androidx.test.runner.AndroidJUnitRunner \
  | tr -d '\r' | tee .tmp/android-e2e/instrumentation.txt \
  || ! grep -Eq '^OK \([1-9][0-9]* tests?\)$' .tmp/android-e2e/instrumentation.txt; then
  adb -s "$serial" logcat -d > .tmp/android-e2e/logcat.txt
  exit 1
fi

# Instrumentation has exited. A background engine result must reach the
# manifest receiver even with no app process, then leave on ordinary launch.
app=com.evbviewer.app
adb -s "$serial" shell pm grant "$app" android.permission.POST_NOTIFICATIONS
adb -s "$serial" shell am kill "$app"
if adb -s "$serial" shell pidof "$app" >/dev/null; then
  echo 'Cold notification test requires the UI process to have exited' >&2
  exit 1
fi
engine_notice() {
  adb -s "$serial" shell cmd notification list | grep -F "|$app|7403|"
}
if engine_notice; then
  echo 'Stale engine alert before cold notification test' >&2
  exit 1
fi
adb -s "$serial" shell am broadcast -n "$app/.EngineAlertProbe"
deadline=$((SECONDS + 10))
until engine_notice; do
  if (( SECONDS >= deadline )); then
    echo 'No engine alert after cold delivery' >&2
    exit 1
  fi
  sleep 0.2
done
adb -s "$serial" shell am start -W -n "$app/.MainActivity"
if engine_notice; then
  echo 'Engine alert survived ordinary launch' >&2
  exit 1
fi
