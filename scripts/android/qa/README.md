# Offline Android update drills

Use a **new, disposable English AOSP arm64 API 35 emulator** with a WebView meeting
the bridge floor. Name it `EvbOta35` (or another `EvbOta*` name). Do not use
an existing installation or a personal device. Set the emulator to airplane
mode before the run. Leave its display awake and unlocked.

From the repository root, after installing dependencies and building the
Android web assets (`android/app/src/main/assets/public/index.html` and
`evb-web-manifest.json`), set `JAVA_HOME` to JDK 21, `ANDROID_HOME` to
the Android build SDK, and put JDK 21, OpenSSL with Ed25519 support, Node,
Python 3, zip and unzip on PATH. For example, if the disposable AVD is
already running on port 5584:

```sh
export ANDROID_SERIAL=emulator-5584
bash scripts/android/qaSignedPair.sh
```

For an additional boot and renderer recovery test first, use
`EVB_QA_BOOT_DRILL=1 bash scripts/android/qaSignedPair.sh`. This installs
a test-signed APK with reserved code 1 and version `0.0.0-drill.123456789`,
runs the actual workspace health and OPFS recovery test, clears the temporary
fixture, then replaces it with the numeric pair below. This verifies drill
boot, not network update eligibility or hosted mirror publication.

The harness makes a temporary Gradle project, generates disposable signing
keys, and builds two real release APKs (106100 and 106110). Numeric versions
are deliberate: the production updater must never install version-code-1
release drills. It calls the production release artifact writer and embeds its
signed manifest, detached signature, changed index blob, ZIP and replacement
APK **only in the test APK**. After building N+1, the harness changes exactly
the channel and connectivity inputs to the updater constructor in the scratch
N app, failing if the source anchor changes. Instrumentation supplies a signed
offline feed and a positive connection decision for one startup. No hook is
added to production sources or the replacement app. No private signing material
is bundled, no URL or signature check is patched, and no network mirror is
required.

1. Stage, cancel and cold-boot. Re-stage, withhold JS readiness for exactly
   two activity starts, then assert the 30-second watchdog restored the APK
   and quarantined the failed OTA. The harness clears only the newly installed
   QA app data before starting the independent successful fixture.
2. Launch the workspace without a check or download click. Its actual startup
   calls the updater plugin. Hold the rollout reconfirmation after the single
   signed index delta is verified. Check the workspace is healthy with no
   pending slot. Release the response and check that slot A becomes pending
   without reloading the activity or losing the live JavaScript context.
3. Stop the process without clearing data. Validate the real APK pair and
   rejection of wrong hash, signer pin and code. Launch the workspace in fresh
   instrumentation and verify the N+1 HTML marker and healthy slot A. Terminate
   only the WebView renderer and verify OPFS recovery without demotion.
4. Use the normal Android Settings UI to allow this specific QA app to install
   from its source. Request replacement through `ApkUpdater`; require
   Android to present an Update button, and tap it. The process hosting the instrumentation
   is expected to die on successful replacement.
5. Start fresh instrumentation to verify installed version and byte digest,
   private-file preservation, the receiver's update report and embedded
   precedence. Retain both SHA-256s from stdout, not the test keys. Discard
   the entire AVD afterwards.

This is offline installed-app QA, **not** a live HTTP feed/range test,
physical-device qualification, actual network classification, or an exercise
of the renderer's update dialog. The permission and confirmation behavior is
specific to the chosen system image and sideload history.

## Channel-switch migration drill (API 36)

This is a separate, disposable same-package test. Set up a fresh, unlocked,
English-language **API 36 ARM64** emulator named `EvbOtaNightly…`. Start
it offline (airplane mode on, Wi-Fi off) with no previous EVB package or
instrumentation. Never point this script at a personal installation. Use JDK 21,
SDK and Build Tools 36.0.0, a full checkout containing the exact Stable .605
source, the verified .605 Android web ZIP, and the normal browser WASM inputs.

```sh
export ANDROID_SERIAL=emulator-5586  # replace with the dedicated AVD's serial
export EVB_QA_605_ZIP=/absolute/path/to/EVB-Viewer-0.1.605-android-web.zip
EVB_APP_VERSION=0.1.606 node scripts/build-android-web.mjs
bash scripts/android/qaChannelSwitch.sh --run
```

For a compile-only check, use `--compile-only`. To build and check the six
fixture packages without installing them, use `--build-only`. Neither proves
an update. The historical ZIP is pinned by SHA-256; the APKs and test runners
are built locally, signed only by a new disposable identity, and checked for
native payloads. The private feed substitutes transport, not signature checks
or the Android installer. No release certificate or production key is needed.

The historical app must request the app-specific installation permission in
Android Settings. The helper checks the EVB Activity, current focused system
screen and exact labelled control before consenting. It then requires the
system's Update confirmation for each replacement. The fixture versions are historical .605 (ABI 5) → candidate .606 (ABI 9) →
.607 Nightly → .607 Stable. These are synthetic candidate version numbers;
they do not describe the shipped .606 app or imply a public Nightly exists.
The app's data and preference must survive. A missing confirmation or failed
assertion fails the drill. Discard the entire AVD afterwards.

For an additional **x86_64** CI run, put `[android-update-qa]` in a same-repo,
non-draft Android PR body and add the `full-ci` label (Android Build runs after
the merge otherwise) **before** the last push. This adds a fixture to
the existing Android Build, not a separate job. Confirm that the Android Build
was selected and the consent step passed for this PR; a docs-only run is not
proof. The fixture verifies the tested merge SHA, uses a fresh hosted API 36
AVD, and requires all four APKs and both
runners to contain DEX. The three candidate APKs must contain only the x86_64 engine. The historical APK and both runners remain DEX-only. Its result is required for this
opt-in run, not reused from another PR. This checks Android package replacement
on x86_64, not ARM64, a physical device, the official production signature, or
a live feed. Do not distribute any of these fixture packages.

## D3 byte-savings measurement

Place ten consecutive release artifact directories beneath one root, named
by their public numeric tags. Set `EVB_ANDROID_TRUSTED_OTA_KEYS` and
`EVB_ANDROID_SIGNING_CERT_SHA256` to the **public** verification inputs.
Run `node scripts/android/measureOtaDelta.mjs ROOT TAG_1 ... TAG_10`, oldest
first. It verifies the releases and reports each transition's unique missing
gzip bytes divided by the actual full ZIP size and the median of nine ratios.
Do not report synthetic test vectors as production history.
