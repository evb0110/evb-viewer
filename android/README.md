# EVB Viewer for Android

The Android app packages the same workspace and verified WASM artifacts as the browser app. It loads from `https://localhost` so updates keep the same browser storage. The app supports Android API 29 and later and requires Android System WebView 124 or later. It does not require Google Play Services.

## Saving a PDF

- Opening a shared PDF creates a working snapshot, **not** permission to replace
  that file. **Save a copy** (after OCR, **Save searchable copy**) opens the
  system picker with a distinct name. After verification, **Open copy** reads
  the provider's new file through a short-lived grant and checks its contents.
  Cancelling or failing the write does not discard the draft.
- To keep editing the same document, choose **EVB documents → Import PDF into
  EVB**. **Save in EVB** publishes a new private revision under the same library
  entry. This is separate from the original. Clearing Recent Files does not
  delete it. Use the library menu to export or share the last saved revision.
  These are local working copies, not backups. WebView may reclaim storage
  under pressure even after a persistence request. Export important edits;
  uninstalling or clearing app data also removes the copies.
- Bridge ABI 2 adds an optional verified copy receipt. Storage writer 2 reads
  both schemas and protects managed source IDs independently of Recent Files.
  A version-1 shell needs the APK upgrade, not a web-only update. Existing drafts
  stay readable without bulk migration. A writer-1 bundle must not be activated
  after writer 2 has used the library.

## Sharing a PDF

Open a PDF and choose **More tools → Share PDF**. On a wider screen, use
**Menu → Share PDF** in the **File** section. Choose the receiving app in
the Android share sheet. EVB Viewer sends a read-only copy with the current edits, including
unsaved annotations and completed OCR. Sharing doesn't save the draft or
change the original. Press **Back** to cancel without sending anything.

This is different from **Share saved copy** in the EVB documents library,
which sends the last saved revision. Share PDF isn't available on decrypted
working copies of password-protected files or older unsaved drafts whose
protection is unknown. To open a PDF from another app, choose **Share → EVB
Viewer** in that app.

## Finding tools on a phone

With a document open, tap **More tools** (⋯) and use **Search tools** to
find actions inside File, Edit, Pages and View. Back returns to the section
you chose. Allow document processing notifications to keep native jobs
running when you switch apps or lock the screen. Tap the notification to
return or choose Cancel. Removing EVB Viewer from Recents cancels running
document work. Update transfers are independent.

Processing pauses when the phone gets too hot, Battery Saver is on, charge
drops to 15% or below while unplugged, or Android ends the background time
allowance. With notifications off, keep EVB Viewer visible. After a pause
or interruption, return to EVB Viewer and choose Resume or Discard. A PDF
recovered after a restart opens separately from your original document.

## Updating a direct-download installation

On a phone, open **Menu → Updates** to jump to the existing Updates section
of Settings. Opening it does not start a check, change channels or install anything.
In a signed release, tap **Check for Updates** for the
full app, even if the web workspace is already up to date. Choose **Download**,
save your work, then **Install update**. If Android opens “Install unknown apps”,
allow this source for EVB Viewer, return and tap **Install update** again.
Review Android’s confirmation and choose **Update**. A cancelled prompt leaves
the old app installed. Reopen EVB Viewer if Android does not return to it.

After tapping **Download**, you can switch apps or lock your screen. Android
13 and later may ask once whether to show notifications. Allow them to see
progress and cancel from the notification, or use **Settings → Updates →
Cancel** even if notifications are off. Tap **Download** again to retry.
When possible the app resumes from the verified release’s partial APK or
reuses completed web assets. Finishing a download never opens the package
installer. Return to the app to start installation.

Android can delay transfers during connectivity or system interruptions.
Force-stopping the app or stopping it in Android’s Task Manager is not the
same as switching apps; reopen the app and check for updates again if needed.

If EVB Viewer postpones installation, save your edits and tap **Install update**
again. Restarting alone does not install an APK. On reopening, EVB Viewer checks
that the release is still offered and verifies the cached package before
offering installation again. Android may reclaim cached downloads.

The automatic check can stage compatible signed web bundles. Settings shows
the transfer progress and still lets you check for a full package. **Install
and Restart** applies a web bundle locally. **Install update** uses Android’s
package installer. Bridge ABI 3 distinguishes these two actions, so earlier
shells receive a full APK offer before they can use the new updater. ABI 4
adds cancellable transfers: a user-initiated data transfer job on Android
14+ or a data-sync foreground service on Android 10–13. This requires a new
APK, not just a workspace update. Automatic checks remain separate: they
never start these transfers and can only stage small, compatible deltas on
eligible unmetered connections.

Automatic checks do not install APKs. The native installer rechecks rollout eligibility and verifies the
signed digest, package, strictly increasing version code and pinned current
signer before handing the APK to Android. No Play services, privileged installer,
or update ownership are required. Device or regional installation policies still
apply. To bootstrap an older shell without the full-check option, install the
latest official APK over the existing app; do not uninstall and erase its data.

## Build and test

Use this repository's pinned Node/pnpm versions, JDK 21, Android SDK 36, Build Tools 36.0.0, NDK 27.1.12297006 and rustup. Set `JAVA_HOME` and `ANDROID_HOME`. From the repository root:

```sh
(cd native && rustup target add aarch64-linux-android x86_64-linux-android && cargo install cargo-ndk --version 4.1.2 --locked)
pnpm install --frozen-lockfile
pnpm exec nuxt prepare
node scripts/build-android-web.mjs
./android/gradlew -p android :app:verifyNoPlayServices :app:testDebugUnitTest :app:assembleDebug :app:assembleDebugAndroidTest
node scripts/android/assertAndroidBundle.mjs android/app/build/outputs/apk/debug/app-debug.apk --debug
```

Don't run workspace Nuxt preparation or typechecking concurrently with the build in the same checkout: they can replace the generated TypeScript config while Vite reads it. Use the generated `android/app/build/outputs/apk/debug/app-debug.apk` to test locally. On Linux with KVM, CI runs `scripts/android/run-emulator-smoke.sh` with that APK and `android/app/build/outputs/apk/androidTest/debug/app-debug-androidTest.apk` against a dedicated API 35 AOSP emulator. The runner refuses to take over an existing emulator on its test port.

The emulator smoke test opens a PDF through Android’s View and Share actions, cancels the share sheet, and then sends the edited PDF to a test-only receiver. It checks the unsaved annotation, read-only grant, and unchanged source bytes. Check Save a Copy and reopening after a process restart on an installed APK. Save a Copy leaves the SAF source untouched; it is not an overwrite operation. The instrumentation suite sends a PNG to the private engine service and compares the PDF digest to the desktop result. Bridge ABI 7 moves immutable snapshots into the service. The APK contains libevb_engine.so for arm64-v8a and, in debug builds, x86_64. The bundle check verifies ELF and APK alignment for 16 KiB pages.

## Android update channels

Stable and Nightly share `com.evbviewer.app`, app/launcher identity, installed
app data and the existing Android signer and signed OTA trust. Stable is the
default. On a channel-aware release, Settings → Updates can opt into Nightly
only after authenticating a compatible current Nightly manifest. Return to
Stable at any time no update is active; if its latest build is not strictly
newer than the installed APK and running OTA floor, EVB keeps the current build
and waits. Switching channels never uninstalls, clears data, restarts the
viewer, or bypasses the Android install confirmation.

Native channel selection is recorded atomically with the OTA state. Changing
the selection invalidates unused staged assets and outstanding offers without
changing the active renderer, trusted slot, storage compatibility or replay
floor. Rescheduled native transfers carry the selection epoch. Cross-channel
installs always use a full authenticated APK; same-channel, compatible
builds may continue to use the existing OTA policy.
If a manual same-signer APK sideload is newer than the installed APK but
older than an already healthy OTA workspace, the verified compatible reader
stays active. An unused slot of the other channel cannot boot. Further updates
use a newer signed full APK while the running workspace is on a different
channel than the installed shell.


`-PevbChannel` labels the installed artifact's version family, not the chosen
feed, package, signing custody or launcher name. Run both release unit variants
in one checkout:

```sh
./android/gradlew -p android :app:testReleaseUnitTest
./android/gradlew -p android -PevbChannel=nightly :app:testReleaseUnitTest
```

Stable version codes retain the existing encoding. Nightly `N` takes reserved
slot 1–9 preceding its base Stable code (e.g. Stable 0.1.606 code 106060,
Nightly 0.1.607-nightly.20261215.1 code 106061, then Stable 0.1.607 code 106070).
Do not reuse a reserved slot or advance a base without its real Stable cut.
Signed release manifest, Android package metadata and native validation must
match. Legacy readers keep their Stable updater; installing the first
channel-aware Stable update unlocks Settings without a reinstall.

## Release

- Keep `EVB_ANDROID_RELEASE_ENABLED` unset until the pre-release device gates pass. An Actions release with `dry_run=true` and `android=true` uses disposable keys, a code-1 APK, and an isolated mirror prefix. Its version label is not accepted by the public updater; this is a packaging drill, not an installed upgrade test.
- For installed update QA, use the [offline signed-pair harness](../scripts/android/qa/README.md) on a fresh AOSP emulator. It feeds artifacts signed by disposable keys directly to the production verifier, tests rollback and real Android installation, and checks preserved app data. This is separate from an HTTP mirror/rollout drill and from physical-device verification.
- Production needs a dedicated `android-release` environment restricted to protected `main`, a long-lived app signing certificate and private keystore, and a distinct Ed25519 OTA key. Keep an independently recoverable encrypted backup of both private keys before publication. Audit `ANDROID_SIGNING_CERT_SHA256` in `packages/contracts/androidRelease.ts` against the real signing certificate. The public repository variables are `EVB_ANDROID_SIGNING_CERT_SHA256`, `EVB_ANDROID_TRUSTED_OTA_KEYS`, `EVB_ANDROID_OTA_KEY_ID`, and `EVB_ANDROID_MIN_SHELL_VERSION_CODE`. Put private material only in the `android-release` environment secrets named by `.github/workflows/release.yml`. With Android enabled, new releases must use the protected-main exact candidate dispatch rather than direct tag pushes.
- Only the release workflow can promote a public package. It binds the APK and signed web bundle to the exact commit and verifies mirror blobs before exposing the release through the stable channel. Don't call a fixture or local repository build a successful release drill.
