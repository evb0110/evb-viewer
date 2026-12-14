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

## D3 byte-savings measurement

Place ten consecutive release artifact directories beneath one root, named
by their public numeric tags. Set `EVB_ANDROID_TRUSTED_OTA_KEYS` and
`EVB_ANDROID_SIGNING_CERT_SHA256` to the **public** verification inputs.
Run `node scripts/android/measureOtaDelta.mjs ROOT TAG_1 ... TAG_10`, oldest
first. It verifies the releases and reports each transition's unique missing
gzip bytes divided by the actual full ZIP size and the median of nine ratios.
Do not report synthetic test vectors as production history.
