# Private Android engine qualification

Only debug builds with `-PevbEngineQa=true` compile this host, asset set
and instrumentation class. Normal debug and all release builds instead
compile the unqualified provider. This trial cannot enable production
admission. Use a disposable API 35
AOSP emulator only, after building the matching Android web assets
and making the two pinned OCR models available locally. From the
repository root with the emulator serial explicitly selected:

```sh
case "$ANDROID_SERIAL" in emulator-*) ;; *) exit 1 ;; esac
(cd android && ./gradlew -PevbEngineQa=true :app:assembleDebug :app:assembleDebugAndroidTest)
adb install -r -t android/app/build/outputs/apk/debug/app-debug.apk
adb install -r -t android/app/build/outputs/apk/androidTest/debug/app-debug-androidTest.apk
for code in eng rus; do
  adb push "resources/tesseract/tessdata/$code.traineddata" "/data/local/tmp/evb-engine-$code.traineddata"
done
adb shell am instrument -w -r -e class com.evbviewer.app.engine.EngineRewriteTest \
  com.evbviewer.app.test/androidx.test.runner.AndroidJUnitRunner
adb logcat -d -s EvbEngineJob
```

The native model store verifies the contract pins at import. The model bytes
are not in either APK. Verify **executed** tests, not skipped assumptions.
Tests force the emulator to sleep and wake, and terminate its workspace
renderer. Never use a real device.

For a cold worker comparison run the same instrumentation command with
`EngineRewriteTest#batch` in a fresh instrumentation process each time.
This restarts workers, **not** the model cache. A cancelled job may
leave a verified model in the isolated QA profile if teardown interrupts
JavaScript cleanup. Report these repeats as cold workers with a potentially
warm model cache. For strictly empty app storage use a fresh disposable AVD
for each measurement. Never clear an existing user profile. Compare output
digests independently of timing and cache conditions.

A single 10-image input cycles the three canonical rasters with one
English + Russian recipe. This measures worker reuse, not coverage of
ten distinct documents. Compare the complete ordered array of hOCR outputs
by digest. Run `#cancelBatch` separately for cancellation after two images.

- `fg` and `bg` are wall time from invocation to result, including native
  snapshot and polling for the latter. Speed ratio is fg divided by bg.
- `pages` in each host is cumulative worker wall time from worker creation.
  For steady pages 2–10 subtract the first value from the last. This does
  not replace the invocation-to-output gate.
- Sample `adb shell ps -A -o PID,RSS,ARGS` every 200 ms through the test.
  Conservative aggregate RSS includes both app processes, instrumentation,
  and all WebView sandboxes in this dedicated emulator. Shared pages may
  count multiple times. A sampled peak is not a hard high-water mark.

The production foreground path remains required: this is a raster-to-hOCR
and cleanup comparison plus a PDF rewrite, not searchable PDF assembly,
full scan cleanup integration, or a user-facing background-job switch.
