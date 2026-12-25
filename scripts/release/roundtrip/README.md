# Private recovery control for M26

Run from the repository root with the project's Node and pnpm versions and installed dependencies.

```sh
node --import tsx scripts/release/roundtrip/roundtrip.ts
pnpm exec vitest run --project unit-scripts tests/unit/scripts/releaseRoundtrip.test.ts
```

The first command defaults to a new directory in `.devkit/gpui/M26/roundtrip`. Use repeated `--scenario NAME` arguments for a subset or `--work ".devkit/gpui/M26/roundtrip/new run"` for a fresh leaf. The harness only accepts a new directory under the repository or home `.devkit`. It takes no profile or document input. Run exclusively in private scratch. Do not use a checkout with a concurrent writer to that scratch.

A run retains `report.json` and each scenario's `fixture` and `clone`, even when a reader fails. They contain synthetic data and absolute paths. Treat an archive moved to another host as evidence only. Generate new fixtures for a rerun. For a dirty checkout, record the diff or source hashes separately alongside the report's Git revision.

The child adapters in `tests/fixtures/release/roundtrip/` run the persistence modules of the released Electron app under Node. `desktop/scripts/old-reader/freeze.mjs TAG` bundles them from a release tag into `desktop/scripts/old-reader/generated/app.mjs`, so the control tests the version people have installed. Freeze again when a newer Electron version is released. `generated/older.mjs` is the same bundle of v0.1.524, the first release with this document store. The loader supplies only a headless Electron host. A fresh writer creates each transaction. The harness copies all profile files and disposable external files, remaps paths and live metadata witnesses, and refuses links, unknown profile files and escaped references. A separate process inspects the clone without recovery. Another performs startup collection and reopens stored documents. A final fresh reader must observe identical recovered state and leave identical file bytes and modes. The fixture must remain unchanged throughout.

The controls check saved and dirty bytes, revision-bound annotation drafts, two recent files with the same basename, Save As followed by a newer edit, workspace directory references, incomplete appends, undo with a longer redo prefix, interrupted rewrite, pending publication on either side of replacement, and an earlier unresolved publication with a displaced original. The last case seeds the previous intent and simulates an unavailable destination during the later Save As. The next process performs real recovery. PDF-shaped payloads are opaque store inputs.

The `draft-*-crash` scenarios check unsaved work itself: ink, shapes, a picture, a comment, highlights with and without a comment, a text box, bookmarks, page labels and the opening page when they were changed or removed, saved notes that were changed or deleted, and work on top of a page change, a finished recognition or the decrypted copy of a file with a password. In the last one the reader must also still know about the password, because its Save asks before it writes the file without one. `work.ts` says what to do and what must come back. Each app does the work with its own tools, is killed, and the other app replays the draft over the same read of the file. `SAVED` and `READ` stand in for that read, because the document bytes are opaque. A draft names only the bookmarks, labels or opening page the user changed: a removed part is there and empty, an untouched one is absent, and one that repeats the file fails. `checkWork` compares the annotations in any order, allows extra fields, and accepts neither a missing nor an additional one. A scenario marked `exchangeOnly` is left out of the legacy control, because the released app loses that work even without the native one. Recognized text that was reviewed but not applied lives in memory in both apps, so there is nothing to exchange.

Four scenarios check that a fault costs no work. `stale-record-crash` puts a window record of an unknown format and one that names a missing document beside the good record: both stay as they are, and the good one still leads to its document. In `full-disk-crash` no manifest, draft or record finds room for its new file: the change, the draft and the save must all be refused, and the last good state must come back. In `unreachable-folder-crash` the folder of the file disappears while the reader keeps working, and in `unreachable-file-crash` a file with an unsaved comment and no private copy does. The next app starts without the file twice, must report the work as unsaved each time and change nothing, and then starts with the file back in place. The folder is renamed; a network drive that answers slowly or with another error is not simulated.

The two deliberate incompatibilities must report `blocked`. Unsupported settings must be quarantined only in the clone, with the original bytes preserved. An escaped reference must stop before reading. The CLI exits zero when all selected controls match expectations, including these deliberate blocks. Unexpected quarantine, unrecognized state, missing references, source mutations, reader failures and other mismatches fail the run. A successful control run grants no activation permission.

## Adapter for the native store

Build the viewer's test target from `desktop/` with `cargo test --locked -p evb-desktop --bin evb-viewer-next --no-run --message-format=json-render-diagnostics`. Select the `executable` from the `compiler-artifact` with `target.name` equal to `evb-viewer-next` and `profile.test` true. Pass its absolute path from the repository root.

```sh
node --import tsx scripts/release/roundtrip/roundtrip.ts --native-store-tests "$test_binary"
```

This runs the legacy control, both cross-reader directions, and the profile of the older release read by the native store. The controller invokes just the ignored `roundtrip::adapter` test in a fresh process for each operation. It sends the synthetic payloads, operation and case in the child's environment and removes both Electron state overrides. The native child opens only the supplied scratch store through the normal live-profile guard. Its kill points and fixture paths are absent from shipping builds. The undo interruption occurs when the native store splits the longer redo prefix for the next edit. For an earlier interrupted publish, the test blocks settlement of the displaced destination during Save As and restores access before the next process opens it.

The M12 paths exercise actual revisions, draft binding, publication, settlement and recovery. The test supplies checkpoint, recent-file and settings envelopes and removes its own clean working directory on graceful exit. It checks references independently. Full startup collection, workspace claim and settings migration require their application owners.

### External adapters

Use `--native-writer "/absolute/path with spaces/tool"` and/or `--native-reader "/absolute/path with spaces/tool"`. Each option names one trusted, headless executable. No shell parsing or implicit arguments are used. A native writer is paired with the legacy reader. A native reader is paired with the legacy writer. Only the legacy control runs the deliberate incompatibilities.

- Work only within the supplied `RT_ROOT`. The host assigns `RT_USER_DATA`, `RT_APP_DATA`, `RT_EXTERNAL`, `EVB_APP_STATE_DIR`, `EVB_APP_TEMP_NAMESPACE`, disposable home and temp paths as in `sandbox.ts`. No network, keyring, real profile, window or background service is needed. The harness assumes trusted code and provides filesystem fixtures, not OS process confinement.
- Implement `write --scenario NAME` using the real native store. Match the operations in `tests/fixtures/release/roundtrip/legacyWriter.ts` and exact inputs in `payloads.ts`. The parent seeds the original and creates the Save As directory. Emit one line starting with `ROUNDTRIP-RESULT ` followed by JSON matching `writerSchema` in `contract.ts`, with writer `native`. For normal scenarios emit `end` equal to `exit` and exit successfully. For a `-crash` scenario stop the transaction at the specified point, flush exactly one newline-terminated result with `end` equal to `crash`, then remain alive without advancing the transaction or performing shutdown cleanup. Bound this wait at 35 seconds and exit unsuccessfully if the parent disappears. The parent validates the exact writer, scenario and end fields, terminates its child through the owned process handle and requires a matching SIGKILL close event before cloning. A self-kill, ordinary exit, timeout, malformed or duplicate marker fails the crash case.
- Implement `read --mode inspect` and `read --mode recover`. Emit the same prefix with a version 1 `readerSchema` observation, reader `native`, and the requested mode. Paths are relative to the sandbox with forward slashes. Digests are lowercase SHA-256 of the exact committed prefix, destination bytes, or canonical draft payload JSON. Verify every referenced prefix, checkpoint, revision binding and path before reporting. Report `work` as `workSchema` describes it for a `draft-*` scenario and as `null` otherwise. Read loaded bytes through the native store during recovery.
- Each child has 30 seconds and 256 KiB per output stream. Keep diagnostics free of private data. Use one process per invocation. Keep both copies on every failure.

The report always records U2 as `not-evaluated`. These controls cover ledger sections 10, 13.2 and parts of 13.3. Media, scan review, signed originals, protected provider state, full workspace claim and UI restoration, installed predecessors, platform-specific termination and installers, and a complete rollback drill remain separate evidence.

## Windows confirmation

On Windows the parent must issue the hard stop through its own child handle. A self-termination via PID appears to the parent as an ordinary status 1 exit. The controlled interruption uses the same protocol on POSIX and Windows.

## Hosted CI

The `desktop_native` job runs the control and every direction after its tests: on Linux for a pull request that changes `desktop/`, this directory or the child adapters, and on Linux, Windows and macOS for every push to `main`. `pnpm run ci:offload -- --lane desktop-build --target win-x64` runs the same steps for a pushed branch. A failed run uploads its `report.json`.
