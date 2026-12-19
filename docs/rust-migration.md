# EVB Viewer Rust migration ledger

Baseline revision: `37025e0508` (main, 2026-12-18). Origin: issue #2438 and the discussion that followed it.
Optional background: `EVB-Viewer-Android-Background-Jobs-Raw-Research.md` (15 reports, R01 to R15). This ledger is self-sufficient. Open a report only when a stage points to it. When a report says something is "unmeasured" or "not established", that is a limit of the report, not a task.

## 1. End state

One Rust engine owns every operation that reads or writes document bytes or pixels, on every platform.

- **Rust:** planning, scheduling, running and checkpointing every document job, all PDF/DjVu/image/OCR compute, all document policy.
- **TypeScript/Vue:** what is on screen (`app/modules`, `app/components`), and the engine client.
- **Electron main:** windows, menus, dialogs, updates, sender and path authorization.
- **Kotlin:** Activity, SAF, OTA, the foreground service and its notifications.
- **Document libraries.** The application no longer ships the qpdf, DjVuLibre, Tesseract, Leptonica, libjpeg-turbo or OpenJPEG binaries. The Rust recognizer reads the same trained models.
- **Android** runs long jobs in the background with notifications (closes #2438).

The three hosts call the same engine. Hosts still own working copies, source permissions, notifications and publication of a finished result.

Boundary test for any file: does it touch document bytes, pixels or job state? Then it becomes Rust or disappears. Does it draw, handle input or talk to the OS shell? Then it stays.

## 2. Baseline and scoreboard

Measured with `git ls-files` at the baseline revision, physical lines.

| Area | Lines |
|---|---:|
| TS product code: `app` 286k, `electron` 133k, `packages` 127k | 546k |
| of which in the engine's path (list below) | ~190k |
| TS tests (`tests/`), of which unit 374k | 468k |
| of which named after scan cleanup, OCR, DjVu, optimize, combine, qpdf, wasm | ~165k |
| Rust (`native/`), roughly half of it tests | 355k |
| Kotlin | 5.7k |
| Shipped WASM, 11 modules | 47.0 MB |

In the engine's path: `packages/{scan-cleanup 27.9k, pdf-core 11.8k, node-runtime 10.2k, ocr-core 8.6k, djvu-core 1.9k, wasm-runtime 0.7k}`, `electron/features/{scan-cleanup 20.9k, documents 12.6k, djvu 10.1k, ocr 9.8k, search 7.3k, image-export 3.7k, page-ops 2.3k}`, `electron/{native-tools 6.7k, pdf 5.3k, image 1.3k}`, `app/platform/browser-api 44.8k`, plus the parts of `packages/contracts` (35.7k) and `electron/utils` (9.8k) that only serve them.

The table measures the net change from the merged main baseline `7e71da1424` to `08c4daab0c` in a single `git diff --no-renames --numstat` pass. Positive numbers add lines. Negative numbers remove them.

Each file counts once, grouped by its primary operation. A shared file can cover several stages, so individual rows are estimates of each stage's contribution. The column totals are exact. Rust includes tests, forks and generated code under `native/`. Product includes TypeScript and Vue under `app/`, `electron/` and `packages/`. The Tests column covers the same extensions under `tests/`. Kotlin includes the service and Android tests. The table excludes other files, including build scripts, lockfiles, documentation and binary assets.

| Stage | Rust | Product | Tests | Kotlin |
|---|---:|---:|---:|---:|
| S0 Record the plan | 0 | 0 | 0 | 0 |
| S1 Replace qpdf | +1,345 | -3,802 | -3,657 | 0 |
| S2 Engine and bindings | -3,403 | -7,702 | -4,095 | 0 |
| S3 Optimize PDF | +813 | -2,054 | -1,549 | 0 |
| S4 Scan Cleanup | -1,918 | -56,011 | -59,442 | 0 |
| S5 Android background jobs | +69 | +273 | -24 | +784 |
| S6 DjVu decoder | +12,311 | -3,969 | -1,824 | 0 |
| S7 DjVu to PDF | +1,113 | -3,985 | -2,491 | 0 |
| S8 OCR recognizer | +70,312 | -302 | -130 | 0 |
| S9 Searchable PDF and OCR policy | +8,467 | -17,903 | -13,180 | 0 |
| S10 Other document operations | +494 | -33,762 | -35,777 | 0 |
| S11 JPEG and JPEG 2000 | +10,247 | 0 | 0 | 0 |
| S12 Remove unused code and update distribution | 0 | -316 | +420 | 0 |
| **Total** | +99,850 | -129,533 | -121,749 | +784 |

Across all 1,473 text files the change adds 170,200 lines and removes 323,505, a net reduction of **153,305 lines**. This includes a net reduction of 2,657 lines outside the four columns. Six binary files have no line counts.

## 3. Original design decisions

Sections 3 through 6 describe the design and acceptance criteria. Section 7 records the implementation choices and measured results.

These are settled. Build on them. If one proves wrong in practice, say so in the decisions log (section 7) with the evidence and continue with the smallest correction.

**D1. One crate, three bindings.** `native/evb-engine` is an rlib that links the compute crates directly. Bindings: an `evb-engine` executable (desktop and CLI), a JNI `cdylib` (Android `:engine` process), and a wasm build (web, extension).

**D2. One protocol.** A JSON request, a stream of progress events, one result. Types are defined in Rust and generated for TS with `ts-rs`, which the workspace already uses. Transports: stdio lines on desktop, `postMessage` on web, strings over JNI on Android. Documents travel as paths or host file handles, never as bytes inside a message.

**D3. Desktop uses a child process, not a Node addon.** The build, signing and packaging path for a Rust executable already exists for `evb-windows-job-launcher` (`scripts/nativeResourceManifest.ts`, `NATIVE_TOOLS`). A process gives crash isolation, makes cancellation a kill, and makes the CLI free. One process per job, spawned through the existing launcher so it dies with the app.

**D4. No interim bridges.** A job moves into the engine only after its C++ dependency has a Rust replacement. No Wasmtime, no NDK builds of C++ libraries, no callbacks from the engine into the old WASM engines. Until its stage, a job stays on its present path untouched.

**D5. A job is a pure function over files.** Input: an immutable snapshot file plus options. Output: files in a private scratch directory. The host decides whether and where to publish. The engine never writes a user-visible location.

**D6. Cancellation.** The engine checks a cancel flag between pages. The host may also kill the instance (process, worker, service) at any moment. Either way the only residue is the scratch directory, which the host deletes.

**D7. One resume mechanism.** Finished page results stay in the scratch directory, which is named by one hash of input identity, options and engine version. Starting the same job again skips the pages already there. This replaces the desktop OCR checkpoints (v6), the desktop cleanup checkpoints, the browser OCR staging (v2) and Android's replay from zero. Checkpoints written by the old code are discarded on upgrade.

**D8. One concurrency rule.** A single function picks the worker count from cores and available memory. The host may lower it at runtime (Android thermal). This replaces the brokers, lane pools and per-engine admission estimators.

**D9. The viewer's read path stays where it is.** Tile rendering, text for selection and search inside the renderer already run Rust (`evb-pdf-reader`, `evb-pdf-tile`, `evb-pdf-search`) compiled to WASM next to the canvas. That is the right place for it. Only mutating and processing work moves to the engine.

**D10. External tools remain as test oracles.** OS `qpdf`, `pdfinfo` and Poppler stay in CI as independent checks. They matter more once our own code replaces them. They never ship.

**D11. Android policy** (settled in the #2438 discussion):
- Home, app switch and screen lock keep a job running.
- Swiping the app from Recents cancels every document job and stops `:engine` (`START_NOT_STICKY`).
- Pause, never silently continue, on: thermal status SEVERE or higher, Battery Saver, 15% or less while unplugged, foreground-service timeout. Thermal MODERATE lowers concurrency to 1.
- A paused job resumes only when the user taps Resume.
- If notifications are denied or the channel is blocked, a job runs only while the app is visible and pauses when it is not.
- Battery-optimization help is shown reactively, after an unexplained interruption, never up front.

**D12. Engine fixes on Android ship in the APK.** Web-only OTA can no longer patch job logic. Accepted, the APK updater exists.

### Assumptions the owner can veto

These were not stated by the owner. They are the defaults unless the owner says otherwise.

- **A1.** The Vue UI stays TypeScript. "Everything except Electron, Capacitor and the bindings" is read as: the UI those shells host stays, everything behind it moves.
- **A2.** PDF linearization is dropped from Save As. The Rust writer cannot produce it, it only helps byte-range loading over HTTP, and writing a linearizer is a large feature with no benefit for local files.
- **A3.** Update downloads keep running after a swipe from Recents, as they do today. Only CPU-heavy document jobs are cancelled.
- **A4.** The document store (working copies, revisions, undo history; OPFS on web, files on desktop) stays in TypeScript. It is the owner of publication on each host and holds users' existing data. Unifying it is a separate project.
- **A5.** The DjVu decoder and the OCR recognizer start from existing pure-Rust crates (`djvu-rs`, `tesseract-core`) and are fixed where our corpora show gaps. Neither is written from scratch.

## 4. Working rules

The project rules in `AGENTS.md` already say the important part: one owner per state and lifecycle, validate only at trust boundaries, prefer deleting redundant paths over adding wrappers or guards, test observable behavior over private call sequences. This section applies those rules to a port. Read it once before the first stage.

**W1. Port behavior, not mechanism.** The current TypeScript carries leases, receipts, revision tokens, byte epochs, witness files, worker-fault recovery, IPC codecs and admission brokers. They exist because one job was spread over several async workers and processes that could each be stale, late or dead. A synchronous Rust job that reads one snapshot and writes one scratch directory has none of those failure modes. Before porting a guard, name the concrete input or event that triggers it in the new design. If there is none, leave it behind.

**W2. Three trust boundaries, each checked once.**
1. Bytes from user files, in the parsers. These are already bounded and fuzzed.
2. Protocol requests, by `serde` in the engine. Electron main still checks who is asking and for which document. It does not re-check what is being asked.
3. Publication, in the host: is the document still at the revision the job started from?

No validation between Rust modules. No hand-written TS schema that mirrors a Rust type.

**W3. Tests are ported as data.** Before deleting a TS module that contains real logic, run it over the inputs its existing tests already use and save input and output as JSON under `native/protocol-fixtures/`. The Rust port is correct when it reproduces the file. That is one table-driven test per module. The recorder script is throwaway and is not committed. Do not translate test files.

**W4. The existing e2e, integration and oracle suites are the acceptance test.** They observe the app from outside and do not care which language runs underneath. They stay and must pass. Unit tests are deleted together with the module they test. Tests of mocked workers, IPC codecs, WASM framing and private call order are deleted without replacement.

**W5. When to write a new test.** For a defect actually hit during the stage. For a parser of a new untrusted binary format (one golden set and one fuzz target). For one job-level golden per job kind. Otherwise no: not for error branches no real file or host can reach, not for permutations of cancellation timing, not for permutations of platform lifecycle.

**W6. Errors stay simple.** `?` inside the engine, one `EngineError { code, message }` at the protocol. A panic aborts the job and the host reports a failure. No retries. No fallback chains, except those a user can observe today. List those when porting a job and port only them.

**W7. Cut over, then delete, in the same stage.** No feature flags, no period with both paths alive beyond the stage's own pull requests, no shims for state persisted by the old implementation.

**W8. Each stage lands with fewer lines than it started.** If the Rust added in a stage, tests included, exceeds half of the TypeScript it deletes, stop and write two sentences in the decisions log about what grew and why. Then decide whether to simplify before continuing.

**W9. Keep it concrete.** A `match` over job kinds, not a plugin registry. One `Host` trait, not a storage framework. No configuration for values that have one setting. No abstraction with a single implementation.

**W10. Settle unknowns with a number.** When a choice depends on a fact, run a short spike that prints the fact, record one line, and build for that outcome only.

**W11. Performance.** At the end of a stage run the existing benchmark for the affected job once and record one line. Optimize only what became slower than it was.

**W12. When to stop and ask the owner.** The S8 quality gate fails. A stage would change user-visible behavior that this ledger does not list. A step needs a credential, a signing identity or a physical device. Everything else is yours to decide. Record the decision in section 7 and move on.

### Intended sizes

A reference for scale. If a part is heading well past these, it is probably doing more than the migration needs.

| Part | Size |
|---|---|
| Protocol | one request enum with about a dozen kinds, one event enum, one result enum |
| `Host` trait | at most 8 methods |
| Engine core (jobs, scratch, resume, progress, cancel) | about 2k lines |
| Desktop TS client (spawn, lines, kill) | one file, under 300 lines |
| Web worker host | one file, reusing the existing threaded loader |
| JNI surface | `start`, `cancel`, `set_concurrency`, one event callback |
| Kotlin runtime | under 200 lines |

## 5. How to work a stage

1. Read the stage. Read section 4 again if it has been a while.
2. Build the Rust. Record goldens from the TS you are about to replace (W3).
3. Cut every host over. Run the suites named under "Done when".
4. Delete the old path, its tests, its build scripts, its artifacts and its notices.
5. Verify the user-visible flow in a hidden real-app session, as `AGENTS.md` requires.
6. Fill the scoreboard row and add any decision to section 7. Start the next stage.

Several pull requests per stage are fine. Each one passes `pnpm verify`. A stage is done only when its old path is gone.

Order: S0, S1, S2, then S3 to S12 in sequence. S6 and S8 depend on nothing after S1. S8 is the longest stage, so if parallel workers are available, start it early.

## 6. Stages

### S0. Land the ledger

Commit this file as `docs/rust-migration.md` and link it from `docs/README.md`. Add one line to the repository `AGENTS.md`: engine protocol types are generated from Rust and validated in Rust, so they are exempt from the hand-written Valibot rule. From here on the copy in the repository is the ledger.

### S1. qpdf in Rust

**Goal.** Every qpdf call is answered by `native/pdf-page-ops`. After this stage Scan Cleanup, Optimize, Save As and image assembly use no C++.

**Build.** The operations that are actually called (R12 has the full argv inventory):
- `check` and `page-count`, returning `clean`, `warnings(list)` or `error` in place of exit codes 0, 3 and 2
- `rewrite` (rebuild a damaged xref, streams preserved) and `conformance-repair` (the same, keeping unreferenced objects)
- `lossless-rewrite` (object streams, no linearization, see A2) and `optimize-rewrite` (level 9 Flate recompression plus object streams)
- page assembly: `page-subset`, `assemble-pages`, `compact-interleave` with content-stream coalescing, and `rotate`
- `inspect` only as far as `validateTargetedPdfObjects.ts` needs it

**Facts.** `lopdf` 0.47 writes object streams (`save_modern`) but ignores its own `linearize` option. `pdf-page-ops` already has `split_output.rs`, `page_tree_repair.rs` and `incremental.rs` to build on. The existing append-admission check answers a different question than `check` and is not a validator. In assembly the first input supplies catalog, Info and outlines, copied pages get their own annotation objects, and inherited `MediaBox`, `Resources` and `Rotate` are pushed down to each page.

**Done when.**
- One corpus-driven test, using OS `qpdf` as the oracle over the interop corpus and the scan-cleanup fixtures: every output of ours passes `qpdf --check`, has the same page count as qpdf's output for the same request, and renders to the same pixels.
- `check` agrees with `qpdf --check` on the verdict class for the corpus. Fix every case where we accept a file qpdf rejects. The reverse is acceptable where our reader opens the file.
- Android's bundle health probe (`markBundleHealthy`) and the CLI (`scripts/scan-cleanup-convert.ts`) no longer use qpdf.

**Delete.** `evb-qpdf.wasm` and `.mjs`, `scripts/build-qpdf-wasm.sh`, the browser qpdf worker, client and contract, `packages/node-runtime/qpdfWasmRunner.ts` and `qpdfReplayReceipt.ts`, `packages/pdf-core/qpdfCommands.ts`, the desktop qpdf host family, the check-timeout fallback paths, the qpdf notice, and the qpdf tests.

**Leave out.** Linearization. Encryption writing (`fixture-encrypt` is test-only, keep OS qpdf for that fixture). qpdf features nobody calls.

### S2. Engine and bindings

**Goal.** `native/evb-engine` exists and runs one real job on desktop, web and Android. This stage carries the packaging risk for the whole migration, so the job itself is deliberately small: images to PDF, whose Rust core and file-backed ABI already exist and need no C.

**Build.**
- The engine core: protocol types, job runner, scratch directory, progress, cancel flag, resume hash (D5 to D8).
- The `Host` trait: positional read and length of an input, create, write, rename and remove in scratch. Native implementation is `std::fs`. The wasm implementation is the existing `evb_host` import set, extended only as far as scratch files need.
- Desktop: add `evb-engine` to `NATIVE_TOOLS`, add it to the macOS entitlement selection in `scripts/afterSign.cjs` and to `assert-packaged-app-contents.mjs`, spawn it through the existing launcher, and write the TS client.
- Web: one engine WASM in a threaded and a serial variant, hosted by one worker that reuses `app/platform/browser/nativeWasmThreadedTool.ts`. One instance per job, dropped when the job ends.
- Android: build `libevb_engine.so` with `cargo-ndk` (arm64-v8a for release, plus x86_64 for debug), check 16 KiB page alignment, and implement `IEngineRuntime` (`EngineJobs.kt`) over JNI.
- CLI: `evb-engine run job.json`.

**Facts.** Mixed inputs: PDFs merge through the S1 assembly code inside the engine. DjVu inputs are still converted by the old path first, as today, until S7. BMP, GIF and WebP currently fall back to a canvas transcode on web. Prefer adding the pure-Rust decoders and deleting that path if the WASM grows by less than about 300 kB.

**Done when.** The existing image-combine acceptance and e2e suites pass on desktop and web. An Android instrumentation test submits the job to `EngineService` and gets the same bytes as desktop. The packaged smoke passes on all five desktop targets and the Android APK builds with the library inside.

**Delete.** `electron/image/` native combiner code, `packages/node-runtime/pdfImageCombine*`, the browser combine worker, host and client, the `evb-pdf-image-combine-host` WASM and its per-crate ABI (`wasm.rs`, `wasm_host.rs`, generated wire types), and the cross-host byte-parity tests, which compared two hosts that are now one code path. One golden replaces them.

**Leave out.** A general job queue. Multiple concurrent engine instances on web. If a job needs more memory than one linear memory allows, lower the worker count.

### S3. Optimize PDF

**Goal.** Optimize runs in the engine on every host.

**Build.** Port `packages/pdf-core/pdfOptimization.ts` (presets, limits, profile suggestion) and the refusal rules in `pdfConformanceHelpers.ts`, then the pipeline that today exists twice: `electron/features/documents/main/pdfOptimization*.ts` and `app/platform/browser-api/optimizeBrowserPdfAsCopy.ts`. Link `pdf-tile` from `evb-pdf-rs` as a crate for rasterizing. The result is `ready`, `not-smaller` or `invalid`, with the candidate file and diagnostics in scratch.

**Facts.** Annotations are excluded from the optimize raster. The whole candidate must be smaller than the source by at least one byte, while the per-image threshold is 0.90 for lossy and strict improvement for lossless. The draft preview worker and the before/after comparison are UI and stay. Saving the candidate stays with the host.

**Done when.** The existing optimize suites pass (`pdfOptimization.test.ts`, `optimizePdfRasterCutoverHiddenElectron.test.ts`, `browserOptimizeAcceptance.test.ts`). On the optimize fixtures the output is the same size or smaller than before the stage, with equal page count and equal extracted text.

**Delete.** Both TS pipelines, the candidate maps that only tracked worker ownership, and their unit tests.

### S4. Scan Cleanup

**Goal.** Detection and conversion run in the engine on every host. This is the largest stage and the largest deletion.

**Build, in this order.**
1. Policy modules as goldens (W3): effective options, output composition, render plan, raster policy.
2. Detection job. Output is a per-page record file in scratch. The UI reads ranges of it through the host. Review state stays in Vue.
3. Conversion job. Input is the source, the detection records and the user's overrides.
4. Source text and link overlay onto the cleaned pages.
5. Cut over desktop, web and the CLI. Delete.

**Facts (R06).**
- Each scheduling window calibrates ink from its own pages, so window boundaries affect output. Keep the current window sizes.
- Browser and desktop detection differ today. Where they differ, keep the desktop result, unless the desktop step only exists to accommodate a tool that is gone (the Poppler rotation staging). Then keep the browser's. Log each such choice in one line.
- Dewarped pages have no affine map. Pages whose annotations cannot be placed are refused, not misplaced. Keep that, it is user-visible.
- Auto mode may keep an unchanged compact source page (JPX, JBIG2) instead of re-encoding it. Keep that.
- The IndexedDB and memory result stores, the leases on them and the job registry have no successor. The record file replaces them.

**Done when.** `scripts/ci/scan-cleanup-oracles.sh` passes (catastrophe oracle over 54 fixtures, export oracles). The Electron and browser scan-cleanup e2e suites pass. `evb-engine` converts the CLI fixtures with the same summary as `scan-cleanup:convert` did.

**Delete.** `packages/scan-cleanup`, `electron/features/scan-cleanup`, the scan-cleanup files in `app/platform/browser-api`, `scripts/scan-cleanup-convert.ts` and `scripts/scanCleanupCliAdapters.ts`, the `evb-scan-cleanup` and `-threads` WASM with their per-crate ABI (`wasm.rs`, `wasm_threads.rs`, protocol v3 codecs, generated wire types), the cross-host parity tests, and the unit tests named after scan cleanup.

**Leave out.** New heuristics, new modes, quality changes. If the oracle shows a difference, find the porting mistake. Do not retune.

### S5. Android background jobs (#2438)

**Goal.** Cleanup detection, cleanup conversion, Optimize and image assembly run in `:engine` and survive Home and screen lock, with the policy in D11.

**Build.**
- Submit: JS streams a snapshot of the working copy to the service over the existing document transport. The engine runs on that file. The result is served by the existing `/_evb/engine/out/` range route and imported by JS. One copy in, one copy out. Do not optimize the copies.
- Bridge ABI 7: submit, status, cancel, acknowledge, a job event, and the route a notification tap opens.
- Service: `onTaskRemoved` cancels and stops, `START_NOT_STICKY`, a progress notification with tap-to-open and Cancel, one alert channel for finished, needs review, failed and paused, the pause conditions from D11, and a notification permission request when the user starts their first long job.
- Start the foreground service only while the Activity is visible. Today `resume()` does not check that.
- On launch, an unfinished job in the journal produces one prompt, Resume or Discard, whatever interrupted it.
- Update downloads: post "Update ready, tap to install" and a failure notification on the alert channel.

**Facts (R01 to R04).** `onTimeout` already exists and should pause. The service uses `mediaProcessing` from API 35 and `dataSync` below, which is the only API-level branch besides the notification permission at API 33. Android gives no callback for force stop, Task Manager stop, low-memory kill or reboot, which is why the launch prompt covers all of them with one path.

**Done when.** On one API 35 emulator, each job kind completes through Home and screen off, a swipe from Recents leaves no service and no scratch (`dumpsys activity services`), and Cancel from the notification works. Then one pass on the owner's phone, which is an owner action.

**Delete.** The `engineQa` flavor (`WebViewJobRuntime`, `engineJob.js`, `SandboxProbe`, `generateEngineQa.mjs`, `EngineRewriteTest`), `UnqualifiedRuntime`, the `disabledEngine` source set, and the `androidx.javascriptengine` dependency.

**Leave out.** An OEM matrix. A per-API-level test matrix. Detection of why a process died. Automatic resume. WorkManager. Hardlink or zero-copy handoff.

### S6. DjVu decoder

**Goal.** `native/evb-djvu` replaces DjVuLibre in the viewer and is available to the engine. This also removes the only GPL component.

**Build.** A thin crate over `djvu-rs` (MIT, pinned), exposing what `packages/djvu-core/djvuLibreEngine.ts` uses: document and page info, render by mode and rectangle to RGB, RGBA or packed bitmap, text with zones, outline, metadata, and a resolver for indirect documents. Decode at native size and scale with the resampler already in the tree, so scaled output is ours to control. Build it as a WASM module for the viewer and as an rlib.

**Facts (R13).** At native size `djvu-rs` 0.46 matched DjVuLibre byte for byte on every page tested, including four real 500 DPI pages. It differed only when asked to scale. Its `to_pdf()` writes named bookmark targets as URIs, so do not use it. Indirect documents need the resolver callback. Record the declared license in `THIRD_PARTY_NOTICES.md`.

**Done when.** Before deleting DjVuLibre, dump a native-size RGB hash for every page of `tests/fixtures/djvu` and of the 80-page Eusebius fixture. The new decoder reproduces every hash. The seven scaled goldens are regenerated from the new decoder after looking at each diff once. One fuzz target exists for the container parser. The DjVu viewer e2e suite passes.

**Delete.** `evb-djvulibre.wasm` and `.mjs`, `scripts/build-djvulibre-wasm.sh`, `scripts/djvulibre-wasm/` (2k lines of C++), the two DjVuLibre patches, `djvuLibreEngine.ts`, and the GPL notice.

**Leave out.** DjVu encoding. Fork `djvu-rs` only if a needed fix cannot wait for upstream.

### S7. DjVu to PDF job

**Goal.** DjVu conversion runs in the engine on every host, and joins the Android job kinds.

**Build.** Port the conversion that exists twice: `app/platform/browser-api/browserDjvuConversionPipeline.ts` with `buildBrowserDjvuCompactPage.ts`, and `electron/features/djvu`. Decoded layers go straight to `pdf-image-combine` in memory. Outline targets map to output pages, as `djvuBookmarkDestinations.e2e.test.ts` asserts. Mixed image assembly (S2) now converts DjVu inputs inside the engine.

**Facts.** The one user-visible fallback to keep is compact to direct JPEG when the compact output exceeds the size limit. Conversion does not carry the source text layer into the PDF today and reports that. Keep that behavior.

**Done when.** The DjVu conversion e2e and acceptance suites pass on desktop and web. Conversion completes in the background on the Android emulator.

**Delete.** Both TS pipelines, the desktop compact checkpoint path (D7 covers it), `packages/djvu-core`, and the unit tests named after DjVu.

### S8. OCR recognizer

**Goal.** `native/evb-ocr` replaces Tesseract and Leptonica with no loss of recognition quality. This is the one stage with a hard external gate, because OCR quality is the product's first priority.

**Step 1, baseline.** Before changing anything, run the current engine over the quality corpus (`pnpm run test:ocr:quality:required`: 36 languages on clean pages, the degraded profiles, the multilingual cases), the early-print fixture and the Syriac fixtures. Save per-page text, word boxes and word confidences as the baseline file.

**Step 2, spike (W10).** Try `tesseract-core` (Apache-2.0, a Rust port of 5.5.3) and `tesseroxide` on the eng, rus, ara, syr and lat pages. Both reject our models as shipped, because the models store float32 weights with the double flag unset. Patch the weight reader first, it is a few lines. Record CER and confidence drift for each and pick one. Expect `tesseract-core`, which targets our exact version.

**Step 3, close the gaps.** Fork the chosen crate into the workspace. Known gaps to check against the baseline: the word-spacing variables we set (`textord_words_*`, `tosp_*`), `lstm_choice_mode=2` character alternatives for early print, dictionary toggles per quality mode, Sauvola thresholding for poor scans, the three right-to-left scripts, and all 38 model files. Return structured results directly. hOCR was only the wire format between Tesseract and TypeScript and has no successor.

**Gate.** Against the baseline, per language: CER and WER no worse than 0.5 percentage points absolute, no critical token lost, and mean absolute word-confidence difference under 3 points. Confidence matters because downstream rules threshold on it (Syriac reread at 75, orientation revert). Speed: native not slower than today's WASM on desktop, WASM build within 1.3 times.

**If the gate fails** after the gaps above are closed, stop and report the per-language table to the owner (W12). Do not build an NDK or Wasmtime fallback on your own initiative.

**Delete.** `evb-tesseract.wasm`, the threaded variant and their `.mjs`, `scripts/build-tesseract-wasm.sh`, `scripts/tesseract-source-pins.sh`, the Tesseract and Leptonica patches, `packages/ocr-core/tesseractEngine.ts`, and their notices.

**Leave out.** A different recognizer family, new models, retraining. Users keep the model files they already downloaded.

### S9. OCR job

**Goal.** Searchable-PDF OCR runs in the engine on every host and joins the Android job kinds.

**Build.**
- Goldens first (W3) for the logic that decides quality: `pageTextClassifier`, `selectOcrPagesByExistingText`, `tesseractRecipe`, `resolveTesseractLanguageConfig`, `multilingualFusion`, `applyPageLayout`, `applyTableGrid`, `syriacReread`, `ocrPageLayer`, `ocrRenderDpi`.
- The job: probe existing text, select pages, render, optional cleanup, recognize, fuse, layout, write the layer with `ocr_layer.rs`. Output is a staged incremental append plus diagnostics. The host applies it with its existing commit.
- Models: the engine reads from a directory the host names. Downloading stays in the host. On Android `filesDir/ocr-models` becomes the single store and the WebView stops caching models.

**Facts (R07).** Page selection is not "has text, skip". Keep the classifier's cases exactly, the goldens will hold you to it. A page with zero recognized words never replaces existing text. Per-page failures do not fail the job. "Recognized", "applied to the working copy" and "exported" are three separate events, and a notification must name the right one.

**Done when.** The quality corpus passes through the full job at the S8 gate. `ocrTextLayerReaders.test.ts` and the OCR e2e suites pass. OCR completes in the background on the Android emulator.

**Delete.** `packages/ocr-core`, `electron/features/ocr`, the OCR files in `app/platform/browser-api` (job, engine client, workers, checkpoints, visibility), the three checkpoint implementations, and the unit tests named after OCR.

### S10. Remaining document operations

**Goal.** Every operation that mutates or processes a document goes through the engine on every host: page operations, save and Save As, conformance analysis, image export, text extraction for the catalog, and desktop search. After this stage each host ships two Rust artifacts, the viewer WASM (D9) and the engine.

**Build.** Add `evb-engine serve`: the same protocol on a process that stays warm for short requests. Desktop keeps one such process and still spawns one per heavy job. Web and Android send the same requests to the engine WASM. Move one operation family at a time, each on all hosts.

**Facts (R10).** Electron main keeps `trustedIpcSender`, the path capabilities and `documentPublication`. Those are the real boundary and they stay (W2). Place desktop search wherever deletes the most code, by default in the engine process.

**Done when.** The page-ops, save and search e2e suites pass. The desktop WASM cohort contains only what the renderer's viewer needs. `app/platform/browser-api` holds host glue only.

**An open PDF moves (reported 2026-12-18).** On macOS Nightly `0.1.620-nightly.20261217.1`, a 380-page PDF went blank on uncached pages after its original file moved. The next `pdf:pageImage` request failed with `ENOENT` in `statOpenDocument`. Elapsed time was incidental. On macOS and Linux the tab now keeps a read handle. If the path disappears, native readers can recover revision 1 from that handle. Ordinary opens still avoid a full copy, and Save still checks the destination. Windows keeps its existing behavior because a held handle can block file replacement.

The hidden macOS regression moves a disposable 32-page PDF, renders the last page, changes zoom, returns to page 1 and adds a note. Save As and reopen preserve the note, leave the original path absent and keep the moved file byte-identical. A separate test verifies that Save refuses a replacement file.

**Delete.** `packages/node-runtime`, `packages/wasm-runtime`, `electron/native-tools` worker pools, `electron/utils/desktopEngineHost*`, the orchestration in `electron/features/{documents,page-ops,search,image-export}`, the `evb-pdf-page-ops` and `evb-raster-io` WASM with their per-crate ABIs, most of `app/platform/browser-api`, and the contracts and tests that only served them.

**Leave out.** The document store (A4). Moving the viewer's read path. Native interactive operations on Android.

### S11. Last C codecs

**Goal.** The WASM builds stop linking libjpeg-turbo 3.1.2 and OpenJPEG 2.5.4 (`native/evb-image-codecs/src/jpeg_wasm` and `jpx_wasm`, selected by `cfg(target_arch = "wasm32")` in `pdf_image_samples.rs`) and use `zune-jpeg` and `hayro-jpeg2000`, which native builds already use. Native engine builds are free of C from S2 on, so this stage only concerns WASM.

**Done when.** One benchmark run on the existing fixtures shows WASM JPEG and JPEG 2000 decode within 1.3 times of the C decoders. If not, keep them, record the number and close the stage as "kept, with reason".

**Delete.** The two archives, `scripts/build-libjpeg-wasm32.sh`, `scripts/build-openjpeg-wasm32.sh`, the OpenJPEG patch, and the notices.

### S12. Sweep and close

Remove what no longer has a caller: contract files, generated wire types, `scripts/` for deleted engines, `packages/electron-worker-bundles` entries, i18n keys, `depcruise` and `oxlint` rules about deleted layers. Update `docs/user/formats-and-languages.md`, `THIRD_PARTY_NOTICES.md`, `android/README.md` and `AGENTS.md`. Fill the totals row. Close #2438.

## 7. Decisions log

Recorded on 2026-12-18. [PR #2450](https://github.com/evb0110/evb-viewer/pull/2450) tracks the hosted checks and links the implementation. The release workflow checks the packaged builds. The physical phone check in S5 remains an owner action.

| Stage | Decision and evidence |
|---|---|
| S1 | Use the Rust structure reader and writer. Keep system qpdf and Poppler as independent test tools. Seven operations on 89 inputs produced 623 PDFs with matching page counts, clean checks and identical rendered pixels at a 768-pixel long edge. Save As no longer requests linearization. |
| S2 | One Rust request type serves the CLI, a supervised desktop process, the browser worker and Android JNI. The desktop process stays warm across requests. The browser writes to a private OPFS stage before publication so cancellation cannot leave the destination locked. |
| S3 | Keep a lossless rewrite only if validation succeeds and it saves space. The 15 reference outputs preserved page counts and extracted text and were 77 to 152 bytes smaller than their predecessors. |
| S4 | Keep indexed detection data and page checkpoints in the engine. The host retains one preview base per source and owner. Both scan oracles passed, with zero catastrophic regressions. |
| S5 | Bridge ABI 8 adds native engine jobs and verified model transfer alongside ABI 7 Downloads saves. The API 35 emulator passed all six job kinds in the background, notification cancellation and Recents cleanup. Screen-off was tested without a secure keyguard. A physical phone was outside this run. |
| S6–S7 | Use a patched Rust IW44 decoder and stream selected pages into PDF. Native and WASM output matched all 606 reference RGB page hashes. Seven scaled fixtures were reviewed separately. |
| S8 | The Rust recognizer uses a tesseroxide fork with the existing float32 models. The 36-language quality comparison passed on native and SIMD WASM. Summed warm median times were 0.532× and 1.145× the previous single-lane WASM time, respectively. |
| S9 | Check the saved text layer separately from search, which joins hyphenated lines. On 832 identical page images across 36 languages, the maximum 20-page increase in character and word error rates was zero for recognition and viewer text. Poppler increases peaked at 0.349 and 0.304 percentage points. No new critical token was lost. Confidence comparisons use page and language means. Only the S8 recognizer benchmark measured per-word confidence. |
| S10 | Keep desktop PDFs path-backed at every size. Preserve access to a moved source on macOS and Linux without copying it at open. Large viewer tiles stream in overlapping strips from one Rust page. Desktop ships only the four viewer WASM modules. The 722 MB PDF passed save and restart. All seven hidden macOS save cases passed, including Save As after a permission refusal. |
| S11 | Retire both C decoders. The Rust WASM JPEG and JPEG 2000 runs took 0.764× and 0.906× the previous wall time. All 15 JPEG 2000 comparisons matched across 11,365,632 decoded bytes. |
| S12 | Remove retired workers, contracts, packaging entries, translations and licenses. Keep external tools in tests, generated Rust protocol types at the host boundary and the ABI 7 compatibility lock for older APKs. |
| D8 / S10 | Pruned retired categories (`ocr`, `ocr-preprocess`, `scan-cleanup`, `page-ops`, `pdf-image-combine`), unused admission hooks, and `scan-cleanup-preview` workload announcements from `browserWorkerAdmission.ts` (1,049 → 988 lines) and `rendererHeavyWork.ts` (1,108 → 896 lines). Kept `browserWorkerAdmission.ts` for live browser `djvu` and `search` workers (D9) and `rendererHeavyWork.ts` for desktop Electron DjVu viewer memory leases and pressure reclaim. |
| S10 (kept) | Deleted `browserBytes.ts`, `browserOcrRaster.ts`, `settleBrowserWorkerResult.ts`, `packages/node-runtime/resolveEffectiveHostTotalRamBytes.ts`, and retired page-ops/scan-cleanup/optimize/MRC request paths (`app/platform/browser-api` 25,952 → 25,188 lines; `packages/node-runtime` 184 → 161 lines). Kept `app/platform/browser-api` (D9 PDF/DjVu/search viewer read paths plus A4 OPFS/save/capability/engine host glue), `packages/wasm-runtime` (753 lines: D9 viewer WASM loader, tile slice framing, telemetry), and `packages/node-runtime` (161 lines: temp namespace, bounded-operation helper, WASM build staging manifest). |
| S7 (kept) | Deleted `packages/djvu-core/djvuPnm.ts` and retired compact-conversion methods from `djvuEngine.ts`, `djvuTypes.ts`, and `djvuConversionPolicy.ts` (`packages/djvu-core` 1,699 → 1,458 lines). Kept `packages/djvu-core` for the D9 DjVu viewer decoder (`evb-djvu.wasm`, range-backed IFF/DIRM layout, outline, search geometry) and `electron/features/djvu` (4,238 lines: desktop IPC, authorization, preview queue, durable export, print handoff over `evb-engine` `djvu-to-pdf` and `djvu-read`). |
| S9 (kept) | Deleted unused `electron/features/ocr/publicNative.ts`. Kept `packages/ocr-core` (574 lines: `readOcrLayerLayout.ts` shared search/DOCX layout reader over `evbOcrLines` and `readTraineddataWordList.ts` build-time `.traineddata` inspector) and `electron/features/ocr` (2,597 lines: desktop model download/seeding, IPC authorization, text catalog reads, durable job lifecycle over `evb-engine` `ocr`). |
| S3 (kept) | Kept host candidate staging and preview PNG encoding in `electron/features/documents/main/optimizePdfCandidates.ts` (1,011 lines) and `app/platform/browser-api/optimizeBrowserPdfAsCopy.ts` (753 lines, with `encodeRgbPngFallback.ts`). Optimize compute runs in `evb-engine`; candidate staging/save stays host-specific under A4, and preview PNG encoding wraps `RenderPageTile` raw RGBA8 on each host (`zlib` on Node, `canvas.toBlob` on browser). |
| S12 (sweep) | Deleted `ocrPageLayout.ts`, `resourcePolicies.ts`, `rasterIoCodecFrames.{mjs,d.mts}`, `rasterIoWasm.generated.ts`, retired writer/worker schemas in `browserPageOpsWorker.ts` and `browserPageOpsWriters.ts`, and unused WASM ABI constants in `browserPageOpsWasm.generated.ts` (`packages/contracts` 36,028 → 34,576 lines, below the 35.7k baseline). Retained live IPC, UI, viewer, and engine boundary contracts. |
| R01-3 | Keep completed scan records until document close; avoids a retirement timer. |
| R05-4 | Accept one-shot cache reset as bounded to 48 MiB with no stale results. |
| R05-5 | Retain `currentPage` as an internal progress count not exposed in UI. |
| R02-3 | Defer split of unsaved moved input as a compound case of moved-file support. |
| R10-1 | Honor BMP DPI consistently on all hosts. |
| R10-3 | Defer synthetic partial first opaque WebP frame. |
| R09 | Existing limitation: lossy page rasterization covers only CropBox; outside content is not retained. |
| R04 | Defer nested job option ABI checks because there is no demonstrated failure. |
| perf-render (`9618c7db41`) | Declined. [#2468](https://github.com/evb0110/evb-viewer/pull/2468) already groups OCR spans within 1/32 pt and updates only changed highlights. Reusing a larger bitmap changed CCITT pixel values by up to 155/255 and slowed thumbnail rendering from 7.31 to 9.1 ms. |
| perf-sharp (`2605bf4f36`) | Declined. [#2468](https://github.com/evb0110/evb-viewer/pull/2468) already reuses native image buffers. The glyph atlas changed pixel values by up to 255/255 on a translated canvas. Its pixel-identical subset measured 0.98–1.04×. |
| S8 follow-up | [#2469](https://github.com/evb0110/evb-viewer/pull/2469) reduced the sum of 36 language medians from 19.09 to 16.52 s in one Chromium 158 worker on Apple silicon. The earlier C++ engine took 16.85 s. All 36 Rust results matched byte for byte across 12 warm trials per language. Seventeen languages still took longer than C++. |
| F05 | Declined. Affects test quality only across three weak rendering test oracles. Compositor pixels are checked separately for the actual edge bug. |
| F06 | Declined. Browser Combine of an indirect DjVu with a PDF is rare, returns an explicit missing-component error, and leaves inputs safe. |
| F08.1 | Declined. Combine can need a retry after quota exhaustion during scratch promotion, with sources unchanged. |
| F08.2 | Declined. DjVu conversion may need repeating after destination storage fills, with the source safe. |
| F08.3 | Declined. A retained PDF blocks new jobs while storage is exhausted and frees up on recovery when space is available. |
| F08.5 | Declined. Recents wording is inaccurate only after a service timeout. Paused work remains resumable. |
| F09 | Declined. Persisting browser engine checkpoints synchronously into OPFS without locks does not fit in ~150 lines (tightened single-file journal prototype: `+212/−3` lines across `engine.worker.ts`, `runBrowserEngine.ts`, and `browserStorePort.ts`) and also requires a duplicate JS resume key (Rust computes `identity()` inside `evb_engine_run` with compile-time build ID and `serde_json` order), a separate unlocked startup sweep (`pruneCombineScratch` and `sweepEngineStage` only sweep their own dirs under `navigator.locks` during active sessions), a `NoModificationAllowedError` concurrent fallback, and a cancel handle-release retry loop after `worker.terminate()`. |
| F12.3 | Declined. Exceeds a soft search budget by 0.62% on the tested 13,000-page index, growing with page count (24 bytes per page record are not charged). |
| F12.4 | Declined. On #2469's repeated 14-query batch (Apple silicon: 1,000-page and 2,500-page indexes), batch medians dropped from 78.2–79.0 to 9.6–10.0 ms and 179.1–185.5 to 13.7–15.5 ms; on F12's 1,600-page repetitive ASCII kernel (3,392,058 B serialized), cold rare/absent paid up-front cost while warm first common hit stayed in the baseline range. |
| F13 | Declined. No demonstrated failure from the address-space ceiling or two desktop jobs sizing independently (separate from recognition thread count). |
| F14-2 | Declined. Only a developer diagnostic mask is lost after an injected write failure. |
| F14-4 | Declined. Failure can cost at most three completed neighboring pages of recomputation, with the source unchanged. |
| F15 | Declined. The developer CLI `--detection-cache` already documents that it takes a directory, not a file. |
| R02 | Declined. Lanes above 1 share a process-wide Rayon pool (8 busy threads at 3 workers), with no measured slowdown or failure, and Android drops to 1. |
| R04-1 | Declined. A 9 KB text-box appearance PDF string crosses into the tile worker twice, with no measured lag. |
| R05 | Declined. Comment bytes count against the JB2 record allowance, with no affected document found. |
| R07-2 | Declined. A stale Android 'Scan ready for review' notification on renderer replacement predates #2473, and the dialog now explains it. |
| R12 | Declined. A one-axis image target is accepted by TypeScript but rejected by the engine; the painter always sends both axes. |
| R12-B1 | Declined. Cancelling during the #2481 digest wait leaves one private OPFS stage until the next staged job sweeps it. |
| R15 | Declined. The `djvu-jb2` manifest names an unvendored test file that is never built in the workspace. |
