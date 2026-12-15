#!/usr/bin/env bash
# Own a single API 36 x64 AVD on a disposable hosted CI VM. This is
# supplemental Android device evidence, never the canonical ARM64 drill.
set -euo pipefail
umask 077

fail() { printf 'Android x64 update QA: %s\n' "$*" >&2; exit 1; }

[[ "${GITHUB_ACTIONS:-}" == true && "${RUNNER_ENVIRONMENT:-}" == github-hosted &&
   "$(uname -s)" == Linux && "$(uname -m)" == x86_64 ]] ||
    fail 'requires a GitHub-hosted Linux x64 job'
[[ "${GITHUB_RUN_ID:-}" =~ ^[0-9]+$ && "${GITHUB_RUN_ATTEMPT:-}" =~ ^[0-9]+$ ]] ||
    fail 'missing hosted run identity'
[[ $# == 1 && -f "$1" && ! -L "$1" ]] || fail 'expected the pinned historical web ZIP'
[[ "$PWD" == "$(git rev-parse --show-toplevel)" ]] || fail 'run from the tested checkout'
[[ "$(git rev-parse HEAD)" == "${GITHUB_SHA:-}" ]] || fail 'checkout does not match the CI tested SHA'
historical=706125a723638b6e6fa104b57d1878177672d68f
if ! git cat-file -e "$historical^{commit}" || ! git merge-base --is-ancestor "$historical" HEAD; then
    fail 'checkout does not include historical Stable .605 source'
fi

expected_zip=4f8f454b7dd23d9cda11d44533fb6b4dab5107e33b2dc7d60e5bb68bf44be586
actual_zip=$(sha256sum < "$1" | cut -d' ' -f1)
[[ "$actual_zip" == "$expected_zip" ]] || fail 'historical .605 ZIP does not match the published SHA-256'
EVB_QA_605_ZIP="$(realpath "$1")"
export EVB_QA_605_ZIP
[[ -f android/app/src/main/assets/public/index.html ]] || fail 'stage the verified current Android web bundle first'

: "${RUNNER_TEMP:?Set the hosted runner temporary directory}"
: "${ANDROID_HOME:?Run the standard Android build setup first}"
: "${JAVA_HOME:?Run the standard Android build setup first}"
[[ -r /dev/kvm && -w /dev/kvm ]] || fail 'accessible hardware KVM is required'
[[ -x "$JAVA_HOME/bin/java" && -f "$JAVA_HOME/release" ]] || fail 'expected the configured JDK'
grep -Eq '^JAVA_VERSION="21([."]|$)' "$JAVA_HOME/release" || fail 'expected JDK 21'
base_sdk="$ANDROID_HOME"
sdkmanager="$base_sdk/cmdline-tools/latest/bin/sdkmanager"
avdmanager="$base_sdk/cmdline-tools/latest/bin/avdmanager"
adb="$base_sdk/platform-tools/adb"
[[ -x "$sdkmanager" && -x "$avdmanager" && -x "$adb" &&
   -x "$base_sdk/build-tools/36.0.0/apksigner" && -f "$base_sdk/platforms/android-36/android.jar" &&
   -d "$base_sdk/licenses" ]] || fail 'Android SDK 36, Build Tools 36.0.0 and accepted SDK licenses are required'

log_dir="$RUNNER_TEMP/evb-android-update-qa-logs"
mkdir "$log_dir"
work="$(mktemp -d "$RUNNER_TEMP/evb-channel-avd.XXXXXXXX")"
emu_pid=
avd="EvbOtaNightlyX64-${GITHUB_RUN_ID}-${GITHUB_RUN_ATTEMPT}"
export ANDROID_SERIAL=emulator-5586
port=5586
device() { "$adb" -s "$ANDROID_SERIAL" "$@"; }
own_device() {
    [[ "$(timeout 5 "$adb" -s "$ANDROID_SERIAL" emu avd name 2>/dev/null | sed -n '1{s/\r$//;p;}' || true)" == "$avd" ]]
}
cleanup() {
    local status=$?
    trap - EXIT
    trap '' INT TERM
    if [[ -n "$emu_pid" ]]; then
        if own_device; then
            timeout 8 "$adb" -s "$ANDROID_SERIAL" emu kill >/dev/null 2>&1 || true
        fi
        # Fall back only to the child started by this launcher, never another AVD.
        if jobs -pr | grep -Fxq "$emu_pid"; then kill -TERM "$emu_pid" 2>/dev/null || true; fi
        for _ in 1 2 3 4 5; do
            if ! jobs -pr | grep -Fxq "$emu_pid"; then break; fi
            sleep 1
        done
        if jobs -pr | grep -Fxq "$emu_pid"; then kill -KILL "$emu_pid" 2>/dev/null || true; fi
        wait "$emu_pid" 2>/dev/null || true
    fi
    rm -rf -- "$work"
    exit "$status"
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

# The unmodified Android setup action supplies build tools and JDK. Only the
# supplemental emulator/guest go in a private SDK so a failed ZIP cannot
# corrupt the ordinary Android lane or be reused by the next attempt.
sdk="$work/sdk"
mkdir -p "$sdk/cmdline-tools/latest"
for part in build-tools platforms platform-tools; do ln -s "$base_sdk/$part" "$sdk/$part"; done
cp -R "$base_sdk/licenses" "$sdk/"
# avdmanager derives the SDK root from the canonical cmdline-tools path.
# Reuse the hosted binaries, but copy their directory rather than symlinking it.
cp -aL --reflink=auto "$base_sdk/cmdline-tools/latest/." "$sdk/cmdline-tools/latest/"
sdkmanager="$sdk/cmdline-tools/latest/bin/sdkmanager"
avdmanager="$sdk/cmdline-tools/latest/bin/avdmanager"
export ANDROID_HOME="$sdk" ANDROID_SDK_ROOT="$sdk"
export ANDROID_AVD_HOME="$work/avd"
mkdir "$ANDROID_AVD_HOME"
image='system-images;android-36;default;x86_64'
for attempt in 1 2 3; do
    printf 'SDK provisioning attempt %s/3: %s\n' "$attempt" "$image" | tee -a "$log_dir/sdk-manager.log"
    if timeout -k 10s 180s "$sdkmanager" --sdk_root="$sdk" --install emulator "$image" 2>&1 | tee -a "$log_dir/sdk-manager.log" &&
       [[ -x "$sdk/emulator/emulator" && -s "$sdk/system-images/android-36/default/x86_64/system.img" ]]; then
        break
    fi
    [[ "$attempt" != 3 ]] || fail 'API36 x64 SDK installation failed after three attempts'
    # Clear failed package downloads only in this job-owned SDK.
    rm -rf -- "$sdk/.temp"
    sleep "$((attempt * 5))"
done

# Refuse any previously attached device and don't use a default adb target.
listed="$(timeout 15 "$adb" devices)"
if awk 'NR > 1 && NF { found=1 } END { exit !found }' <<< "$listed"; then
    fail 'unexpected pre-existing ADB device'
fi
printf 'no\n' | timeout 60 "$avdmanager" create avd --name "$avd" --package "$image" > "$log_dir/avd-manager.log" 2>&1
"$sdk/emulator/emulator" -avd "$avd" -port "$port" -accel on -no-window -no-audio \
    -no-snapshot -no-boot-anim -gpu swiftshader_indirect -cores 2 -memory 3072 \
    > "$log_dir/emulator.log" 2>&1 &
emu_pid=$!

booted=false
deadline=$((SECONDS + 240))
while (( SECONDS < deadline )); do
    kill -0 "$emu_pid" 2>/dev/null || fail 'emulator exited before boot'
    if own_device && [[ "$(timeout 5 "$adb" -s "$ANDROID_SERIAL" shell getprop sys.boot_completed 2>/dev/null | tr -d '\r' || true)" == 1 ]]; then
        booted=true
        break
    fi
    sleep 2
done
[[ "$booted" == true ]] || fail 'emulator did not boot in 240s'
prop() { timeout 10 "$adb" -s "$ANDROID_SERIAL" shell getprop "$1" | tr -d '\r'; }
[[ "$(prop ro.kernel.qemu)" == 1 && "$(prop ro.build.version.sdk)" == 36 && "$(prop ro.product.cpu.abi)" == x86_64 ]] ||
    fail 'owned emulator is not the exact API36 x86_64 guest'
locale="$(prop persist.sys.locale)"
if [[ -z "$locale" ]]; then locale="$(prop ro.product.locale)"; fi
[[ "$locale" == en-US || "$locale" == en_US ]] || fail 'expected the English AOSP consent UI'
device shell cmd connectivity airplane-mode enable
device shell svc wifi disable
offline=false
deadline=$((SECONDS + 25))
while (( SECONDS < deadline )); do
    if [[ "$(device shell settings get global airplane_mode_on | tr -d '\r')" == 1 &&
          "$(device shell settings get global wifi_on | tr -d '\r')" == 0 ]]; then
        offline=true
        break
    fi
    sleep 1
done
[[ "$offline" == true ]] || fail 'owned emulator must have airplane mode on and Wi-Fi off'
device shell input keyevent KEYCODE_WAKEUP
device shell wm dismiss-keyguard
installed="$(timeout 10 "$adb" -s "$ANDROID_SERIAL" shell pm list packages com.evbviewer.app)"
[[ -z "$installed" ]] || fail 'owned emulator must have no EVB install'
{
    printf '%s\n' 'Supplemental Android QA (not ARM64 evidence)'
    printf 'tested_sha=%s\nsdk=%s\nabi=%s\nimage=%s\nlocale=%s\n' \
        "$GITHUB_SHA" "$(prop ro.build.version.sdk)" "$(prop ro.product.cpu.abi)" "$image" "$locale"
    printf 'build_fingerprint=%s\n' "$(prop ro.build.fingerprint)"
    printf 'build_tools=36.0.0\n'
    grep '^JAVA_VERSION=' "$JAVA_HOME/release"
    grep '^Pkg.Revision=' "$sdk/system-images/android-36/default/x86_64/source.properties"
    printf 'historical_zip_sha256=%s\n' "$actual_zip"
} | tee "$log_dir/receipt.txt"
bash scripts/android/qaChannelSwitch.sh --run-x64-supplement 2>&1 | tee "$log_dir/consent-and-instrumentation.log"
