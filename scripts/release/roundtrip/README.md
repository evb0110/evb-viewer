# Private recovery control for M26

Run from the repository root with the project's Node and pnpm versions and installed dependencies.

```sh
node --import tsx scripts/release/roundtrip/roundtrip.ts
pnpm exec vitest run --project unit-scripts tests/unit/scripts/releaseRoundtrip.test.ts
```

The first command defaults to a new directory in `.devkit/gpui/M26/roundtrip`. Use repeated `--scenario NAME` arguments for a subset or `--work ".devkit/gpui/M26/roundtrip/new run"` for a fresh leaf. The harness only accepts a new directory under the repository or home `.devkit`. It takes no profile or document input. Run exclusively in private scratch. Do not use a checkout with a concurrent writer to that scratch.

A run retains `report.json` and each scenario's `fixture` and `clone`, even when a reader fails. They contain synthetic data and absolute paths. Treat an archive moved to another host as evidence only. Generate new fixtures for a rerun. For a dirty checkout, record the diff or source hashes separately alongside the report's Git revision.

The child adapters in `tests/fixtures/release/roundtrip/` run the checkout's Electron persistence modules under Node. The loader supplies only a headless Electron host. A fresh writer creates each transaction. The harness copies all profile files and disposable external files, remaps paths and live metadata witnesses, and refuses links, unknown profile files and escaped references. A separate process inspects the clone without recovery. Another performs startup collection and reopens stored documents. A final fresh reader must observe identical recovered state and leave identical file bytes and modes. The fixture must remain unchanged throughout.

The controls check saved and dirty bytes, revision-bound annotation drafts, two recent files with the same basename, Save As followed by a newer edit, workspace directory references, incomplete appends, undo with a longer redo prefix, interrupted rewrite, pending publication on either side of replacement, and an earlier unresolved publication with a displaced original. The last case seeds the previous intent and simulates an unavailable destination during the later Save As. The next process performs real recovery. PDF-shaped payloads are opaque store inputs.

The two deliberate incompatibilities must report `blocked`. Unsupported settings must be quarantined only in the clone, with the original bytes preserved. An escaped reference must stop before reading. The CLI exits zero when all selected controls match expectations, including these deliberate blocks. Unexpected quarantine, unrecognized state, missing references, source mutations, reader failures and other mismatches fail the run. A successful control run grants no activation permission.

## Adapter for the native store

Use `--native-writer "/absolute/path with spaces/tool"` and/or `--native-reader "/absolute/path with spaces/tool"`. Each option names one trusted, headless executable. No shell parsing or implicit arguments are used. A native writer is paired with the legacy reader. A native reader is paired with the legacy writer. Only the legacy control runs the deliberate incompatibilities.

- Work only within the supplied `RT_ROOT`. The host assigns `RT_USER_DATA`, `RT_APP_DATA`, `RT_EXTERNAL`, `EVB_APP_STATE_DIR`, `EVB_APP_TEMP_NAMESPACE`, disposable home and temp paths as in `sandbox.ts`. No network, keyring, real profile, window or background service is needed. The harness assumes trusted code and provides filesystem fixtures, not OS process confinement.
- Implement `write --scenario NAME` using the real native store. Match the operations in `tests/fixtures/release/roundtrip/legacyWriter.ts` and exact inputs in `payloads.ts`. The parent seeds the original and creates the Save As directory. Emit one line starting with `ROUNDTRIP-RESULT ` followed by JSON matching `writerSchema` in `contract.ts`, with writer `native`. For normal scenarios emit `end` equal to `exit` and exit successfully. For a `-crash` scenario stop the transaction at the specified point, flush exactly one newline-terminated result with `end` equal to `crash`, then remain alive without advancing the transaction or performing shutdown cleanup. Bound this wait at 35 seconds and exit unsuccessfully if the parent disappears. The parent validates the exact writer, scenario and end fields, terminates its child through the owned process handle and requires a matching SIGKILL close event before cloning. A self-kill, ordinary exit, timeout, malformed or duplicate marker fails the crash case.
- Implement `read --mode inspect` and `read --mode recover`. Emit the same prefix with a version 1 `readerSchema` observation, reader `native`, and the requested mode. Paths are relative to the sandbox with forward slashes. Digests are lowercase SHA-256 of the exact committed prefix, destination bytes, or canonical draft payload JSON. Verify every referenced prefix, checkpoint, revision binding and path before reporting. Read loaded bytes through the native store during recovery.
- Each child has 30 seconds and 256 KiB per output stream. Keep diagnostics free of private data. Use one process per invocation. Keep both copies on every failure.

The report always records U2 as `not-evaluated`. These controls cover ledger sections 10, 13.2 and parts of 13.3. Native migration and bidirectional proof await M12 and M23. Media, scan review, signed originals, protected provider state, full workspace claim and UI restoration, installed predecessors, platform-specific termination and installers, and a complete rollback drill remain separate evidence.

## Windows confirmation

On Windows the parent must issue the hard stop through its own child handle. A self-termination via PID appears to the parent as an ordinary status 1 exit. The controlled interruption uses the same protocol on POSIX and Windows. The Linux controls establish the POSIX behavior only. Under ledger D25 a Windows 11 run remains necessary to confirm the Node child lifecycle, handle release, NTFS recovery and the eventual native adapter. Do not infer a Windows result from a Linux receipt.
