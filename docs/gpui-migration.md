# EVB Viewer desktop migration ledger · Rust and GPUI

**Execution ledger · draft 6 · 19 December 2026 · Desktop only · Ready to implement · No stage has started**

| Item | Value |
|---|---|
| Task | Build the native Rust and GPUI desktop reader for Windows, macOS and Linux beside the shipping Electron app, stage by stage, until it can replace it. |
| Reader | The implementing agent. Section 0 is the contract. Section 14 is the work. Sections 1–13, 15 and the appendices are the specification that the stages cite. |
| Audience of the product | Most target users read, search and annotate large historical books on Windows 10 or 11. Give older PCs, integrated graphics and rotating disks extra performance coverage. Use 2 GiB as a stress case. |
| Required desktop platforms | Windows x64 and ARM64, macOS 14+ Apple Silicon, Linux x64 and ARM64 with the current glibc floor. Direct installers and the Windows Store are separate delivery obligations. |
| Source of record | [EVB Viewer 0d75f5d0235cbd3424521bf6a9c93b075cba3464](https://github.com/evb0110/evb-viewer/tree/0d75f5d0235cbd3424521bf6a9c93b075cba3464), tree `9ccbce8a0d7b89e3739f1c2e581057ae000ba8ad`, called BASE. All EVB links below use this immutable revision unless labelled otherwise. When draft 6 was written `main` was `0a89e75d07`. It differs from BASE in 68 files, nine of which this ledger cites: `.github/workflows/store-appx.yml`, `README.md`, `THIRD_PARTY_NOTICES.md`, `app/modules/document-viewer/layout/pdfViewportGeometry.ts`, `docs/user/formats-and-languages.md`, `native/evb-djvu/src/render.rs`, `packages/contracts/ocrLanguages.ts`, `scripts/generateElectronBuilderResources.ts` and `scripts/nativeResourceManifest.ts`. M00 handles the difference. |
| Candidate | A Rust desktop executable on GPUI 0.3.0 from crates.io (tag `v0.3.0`, `531fd5df2f7f`). The existing Rust engine keeps every document operation and runs in separate processes. |
| Evidence status | Existing code, prior measurements and independent reproductions are separated from targets and unrun checks below. There is no measured native EVB application result yet. |
| Authority | Section 0.2. In short: build, test and land everything through M27 without asking, then cut the Nightly cutover release (M28, D24). Nightly releases are pre-authorized. Stop before anything reaches Stable, the Store or a wider rollout. |

**Start here.** Read section 0, then the stage you are on in section 14. Open a reference section when the stage cites it. Begin with M00, then run M01 and M02 side by side.

## Contents

- [0. Execution contract](#0-execution-contract)
- [1. Outcomes and scope](#1-outcomes-and-scope)
- [2. Evidence register and baseline reconstruction](#2-evidence-register-and-baseline-reconstruction)
- [3. Architecture and ownership decisions](#3-architecture-and-ownership-decisions)
- [4. Dependency, build and platform feasibility](#4-dependency-build-and-platform-feasibility)
- [5. Rendering, memory and responsiveness](#5-rendering-memory-and-responsiveness)
- [6. Measurement protocol and product targets](#6-measurement-protocol-and-product-targets)
- [7. Workspace, commands and host integration](#7-workspace-commands-and-host-integration)
- [8. Document semantics, selection and accessibility](#8-document-semantics-selection-and-accessibility)
- [9. Editing and document operations](#9-editing-and-document-operations)
- [10. Persistence, recovery and failure containment](#10-persistence-recovery-and-failure-containment)
- [11. OCR, scan cleanup, print and export gates](#11-ocr-scan-cleanup-print-and-export-gates)
- [12. Assistant, external automation, privacy and trust](#12-assistant-external-automation-privacy-and-trust)
- [13. Distribution, upgrade and return to a known-good build](#13-distribution-upgrade-and-return-to-a-known-good-build)
- [14. Stages](#14-stages)
- [15. Verification, deletion and kill criteria](#15-verification-deletion-and-kill-criteria)
- [16. Scoreboard](#16-scoreboard)
- [17. Decisions log](#17-decisions-log)
- [18. Needs the owner](#18-needs-the-owner)
- [Appendix A. Reader command and keyboard reconciliation](#appendix-a-reader-command-and-keyboard-reconciliation)
- [Appendix B. Engine and boundary inventory](#appendix-b-engine-and-boundary-inventory)
- [Appendix C. Reproducible fixture manifest](#appendix-c-reproducible-fixture-manifest)
- [Appendix D. Acceptance crosswalk at the source pin](#appendix-d-acceptance-crosswalk-at-the-source-pin)
- [Provenance](#provenance)

## 0. Execution contract

### 0.1 End state

One native Rust application replaces the Electron desktop client on Windows, macOS and Linux.

- **Rust UI process (`desktop/`):** windows, workspace, document sessions, the document store, viewport planning, presentation, input, commands, OS integration, updater and the assistant host.
- **Rust engine (`native/`):** unchanged owner of every operation that reads or writes document bytes or pixels. It runs in separate processes, as it does under Electron today.
- **Gone from desktop at the end:** Electron, Chromium, Node, preload and IPC adapters, the desktop Vue renderer and the desktop WASM packaging.
- **Untouched:** the web reader, the Chrome extension and Android stay on Vue and WASM. The shipping Electron app keeps releasing on Stable and the Store until M30. On the Nightly channel the native app replaces it at the cutover of D24.

The priority order in section 1.1 decides every trade. Document safety comes first, then OCR and text fidelity, then cost of ordinary reading, then download and startup, then ownership clarity, then breadth and accessibility.

### 0.2 Authority and stop list

You may do all of the following without asking:

- Create and change code under `desktop/`.
- Make additive changes to `native/` that a stage names, such as the engine `view` mode in M04. The Electron app must behave the same afterwards.
- Change CI, the changed-area classifier, `scripts/` and `docs/` as the stages require. This ledger is the request for that check infrastructure.
- Build unsigned or ad hoc signed packages under the development identity in D12 and install them on fleet test hosts and disposable accounts.
- Land every pull request on `main` through the repository's normal ending (`land-pr`). `desktop/` is not part of any shipped installer until a Nightly carries it under D24.
- Publish Nightly releases at any stage, as often as useful, under D24.

Stop and ask the owner only when one of these is true:

1. The next step needs a credential, a signing identity, a Store or notarization account, or a physical device you cannot reach. Signing a Nightly inside the hosted release workflow from repository secrets (D24) is not this case.
2. The next step would reach users outside the Nightly channel: the Stable channel, a Store submission, or any wider rollout. That is M29 and later. Nightly is pre-authorized (D24).
3. The next step would write to a real user profile or a user's own documents. Use disposable copies and synthetic profiles everywhere else. A Nightly that meets the D24 guardrail is not this case.
4. The next step deletes or retires Electron, web, extension or Android code. That is M30.
5. A stage would change user-visible behaviour of the shipping Electron app. Replacing it on Nightly under D24 is not this case.
6. A kill criterion in section 15.4 is met after the bounded fix it allows, or an M10 pass line still fails after one fix attempt.
7. The OCR quality gate or a data-loss check (G08) fails and you cannot find the cause.

Everything else is yours to decide. Record the decision in section 17 and continue. Evidence that needs hardware the fleet lacks goes to section 18 and never blocks building (AS4).

### 0.3 Settled decisions

D01–D07 are in section 1.3. The decisions below settle every item that draft 4 left open or proposed. Build on them. If one proves wrong in practice, write the evidence in section 17 and continue with the smallest correction.

**D08. GPUI pin.** Use `gpui = "=0.3.0"` and its platform family from crates.io with the lockfile committed. The tag is [v0.3.0](https://github.com/zed-industries/gpui/tree/531fd5df2f7fb9c6f8406f885c5254dfa5755ba9). Do not track `main`. When a stage needs an upstream fix, prefer a workaround in EVB code. Otherwise carry the smallest patch as a vendored crate under `desktop/vendor/` wired through `[patch.crates-io]`, the way `native/` vendors `djvu-iw44`. Record each patch and its upstream issue in section 17 and rerun the M03 probes.

**D09. Rendering runs in engine processes.** The UI process links no PDF, DjVu or codec code. Each open document gets one long-lived `evb-engine view` process that serves tiles and viewer data over pipes with bounded framed copies. Cancelling stuck work means killing that process and reopening from the same revision. Closing a document or retiring an idle one frees its memory by process exit. Durable jobs (OCR, cleanup, export, save) keep using `evb-engine run`. This is candidate E of section 3.4 with one engine binary on disk.

**D10. Raster tiles only.** The native viewport draws CPU-rasterized tiles from the engine. No display-list interpreter is built (section 5.2 item 6).

**D11. One UI package.** `desktop/` is its own Cargo workspace with its own toolchain file (Rust 1.100.0) and lockfile. It holds one package, `evb-desktop`, with modules as in section 3.5. Split a crate only when a second consumer exists. `native/` keeps Rust 1.92.0. The two meet at the engine's process protocol.

**D12. Development identity.** Through M26 and until the M28 cutover, native builds default to "EVB Viewer Next" (`evb-viewer-next`, `com.evb.viewer.next`, Cargo fallback `0.1.0`). Next has its own profile, no updater, file associations or shell registrations, and stays clear of EVB Viewer’s installer process checks. On 20 December 2026 the owner chose to promote the native app to "EVB Viewer" on Nightly after M27. It keeps the existing profile (U2 and U3), file associations, shell registrations, updater policy and package identities (D18). The workflow supplies one version for the binary, updater and packages, using the tilde form for Debian prereleases.

**D13. Text input.** M03 tries three routes in this order and takes the first that passes the section 8.2 vectors on all three systems: GPUI's text system as shipped, GPUI with a vendored fix for the bidi defects (D08), then EVB-owned line layout that shapes with the fonts and shaping code the engine already uses for FreeText appearances and paints glyph runs through GPUI. Record the result. A fourth route is a kill criterion, not a task.

**D14. Document store.** The UI process gets a Rust implementation of the existing on-disk store (manifest version 1, section 10.1). It reads and writes the same files as `packages/document-store`. Correctness is shown by goldens recorded from the TypeScript implementation (W3) and by the old reader opening native-written copies. The TypeScript store stays for web and Android.

**D15. Secrets.** Native secrets live in a separate versioned store behind the OS credential service. `providers.json` and its Electron `safeStorage` blobs are never rewritten. An entry the native app cannot read asks for reauthorization (section 10.1).

**D16. Localization and design.** The locale source stays `packages/i18n-app/messages/*.ts`. A build step exports those messages to data that `desktop/` embeds, so the keys, the nine locales and the locale parity check keep one source. Port design tokens by semantic name from the existing token set and reuse the existing icon set, as a starting point (D26).

**D17. Printing.** macOS keeps the existing Swift helper. Linux hands the prepared PDF to the print portal, falling back to CUPS. Windows shows the native print dialog and sends engine-rasterized pages at bounded printer resolution to the device context. M09 proves one document on each.

**D18. Packaging and updates.** Installers must keep today's identities so old clients can update into the native build: NSIS per user on Windows, DMG and update ZIP on macOS, deb on Linux, AppX for the Store. In M09 try `electron-builder --prepackaged` on the native app directory first, because it reproduces the current installer identity and update metadata. If it cannot package a non-Electron directory, write the NSIS, deb and AppX scripts that reproduce the same identities. The native updater is a Rust selector that verifies metadata, digest and publisher, then hands off to the verified installer (section 13.1). At M26 rehearse the production identity privately on disposable accounts only (U2 and U3). The native app first ships and takes over updates and shell registrations at M28.

**D18 implementation (M26, partial).** M09 established the `electron-builder --prepackaged` route. `desktop/scripts/package.mjs` defaults to Next and can stage a private production-identity package. The Rust updater rechecks eligibility, GitHub asset records, digests and publisher policy at handoff. It has separate Windows launcher and macOS helper binaries. Direct macOS and Windows builds start the updater once per interactive profile. They hold a restart while documents, prompts, pending opens or settings writes remain. The production identity shares the old client's profile lock and inspects the document store before recovery. Full workspace and provider preservation and installed delivery remain open.

**D19. Comparison scope.** A, the shipped Electron app, is the baseline. E is what gets built. B, C, D and F in section 3.4 are not built unless a named measurement in section 15.4 calls for one.

**D20. Measurement.** One scripted harness drives both apps the same way. Default is five warm runs per case per host, reported as raw values and medians (W11). The full protocol in section 6.2 applies only when a result lands within 10% of a gate, or when the owner asks.

**D21. Targets.** G01–G10 in section 6.3 are frozen as written. Changing one needs the owner.

**D22. M10 is a checkpoint.** At M10 you evaluate the pass lines in section 14, post the packet to the owner as a status message and continue with M11 when every line passes. A failed line is stop condition 6.

**D23. Owner gates.** M29 and M30 each need the owner's explicit go-ahead. Prepare everything up to the gate, then report. The owner gave the M28 go-ahead for the Nightly channel on 19 December 2026 (D24).

**D24. Nightly cutover and intermediate Nightlies.** The finish line is a real Nightly after M27 (M28), cut through the existing Nightly path: `pnpm run release:nightly:publish` (`scripts/release/release-nightly.mjs`), which dispatches `.github/workflows/release.yml` with channel `nightly`. In that release the native app replaces the Electron desktop build on the Nightly channel for macOS, Windows and Linux. Before it, publish as many Nightlies as useful without asking. One release is in flight at a time, under the repository's existing release rules.
- **Guardrail.** A Nightly may carry the native desktop app in place of Electron only once (a) an installed Electron Nightly updates into it (U3 and the legacy-to-candidate row of section 13.1, through the existing updater on macOS and Windows and a deb upgrade on Linux) and can return to a known-good build (U2 and section 13.3, for Nightly), (b) no G08 or data-loss check is failing, and (c) it opens, reads and saves PDF and DjVu without regressing a user's documents. Until then Nightlies keep shipping Electron and the native code lands unpackaged under `desktop/`.
- **Return path.** For Nightly, the known-good build is a higher-version Nightly published through the same path (section 13.3 item 6). Nightly sorts below the Stable of the same number, so a downgrade cannot be forced (section 13.1).
- **Signing.** `release.yml` signs and notarizes from repository secrets: `CSC_LINK` and `CSC_KEY_PASSWORD` with `APPLE_API_KEY`, `APPLE_API_KEY_ID` and `APPLE_API_ISSUER` for macOS, required for every public release, and `WIN_CSC_LINK` and `WIN_CSC_KEY_PASSWORD` for Windows, required when the `EVB_WINDOWS_UPDATER_PUBLISHER` repository variable is set, which signed Nightlies also need. Native Nightly packages are signed inside that workflow. Wiring them into those steps is M26 work, not an owner request.
- **Identity and version.** The M28 Nightly uses the D12 production identity and must sort strictly above the latest Electron release.
- **Waiver and scope.** Section 18 items 1–5 are waived for Nightly publication. They still apply to M29. Stable, the Store, web, the extension and Android are untouched. Electron keeps shipping on Stable and nothing is deleted before M30.

**D25. Windows test scope (owner, 19 December 2026).** Windows testing is limited to Windows-specific mechanisms and Windows-only blockers:
- Direct3D presentation, device loss and RDP recovery;
- Windows IME and UI Automation;
- the Job Object and child-process lifecycle;
- NTFS sharing, locking and atomic-replace semantics;
- Unicode and Cyrillic profile paths;
- Windows print and clipboard;
- the installer, the updater, and U2 and U3 on Windows;
- the AS8 floor;
- any defect seen only on Windows.

Everything else is proven on macOS and Linux. Windows coverage for those behaviours comes from the hosted `desktop_native` Windows builds plus one batched Windows run of the stage's final build at M07, M10, M25, M27 and M28. `bgk-win10` runs only at M03 (frames and floor), M10, M27, M28, and for packaging changes. Windows performance numbers are taken at M01, M07, M10 and M25 only. Iterate on fixes on macOS and Linux, and use Windows to confirm them. Where a stage's "Done when" says "each lane" or "every lane", the Windows lanes are held to this scope and these batched runs.

**D26. Visual design is not bound to the Electron app (owner, 19 December 2026).** The native app must match the Electron app's behaviour, commands, the nine locales, keyboard reach and accessibility. Its look may differ wherever that is easier in GPUI or better for users: spacing, typography, colours, component shapes and layout details. D16's token port is a starting point. Keep semantic token names and the existing icon set where they help. No pixel or style parity check with Electron is required. Behaviour checks still apply: Appendix A, the AT checks, and labels fitting at 100% and 200% scale.

**D27. Nightly-speed verification (owner, 20 December 2026).** The goal is a Nightly, so verification is relaxed wherever that is safe. This narrows D25 and the per-stage proof rules in sections 5, 6, 14 and 15:
- **One system per stage.** A stage develops and verifies on one existing system: BGK Linux for window and real-input lanes, the Mac for builds and windowless checks, and hosted CI as the normal gate. Hosted `desktop_native` builds keep Windows and macOS compiling.
- **Windows only when critical.** `bgk-win11` runs only Windows-only blockers: the installer and updater (U2, U3 on Windows), Windows-specific APIs and integrations from D25's list, the Direct3D renderer fallback, and any defect seen only on Windows. There are no per-stage Windows P-lane batches, and `bgk-win11` is not a per-stage queue. D25's batched runs at M07, M10 and M25 become a single smoke of the CI-built executable; M27 and M28 keep the full installer and updater checks.
- **macOS windows at milestones.** macOS window and real-input checks run only through the release track's hosted macOS job, at M10, M24/M25 and M27. Stages in between record nothing for macOS windows.
- **Performance at two points.** Paired Electron comparisons (five runs) are taken at M07 and M25 only. Other stages need functional checks, not performance runs. W13's "each platform in the same stage" is replaced by these points.
- **Parallel stages.** Every stage whose dependencies are met starts at once. M10 is a checkpoint packet, not a gate: the owner has committed to GPUI, so stop condition 6 no longer halts the run. A stage listed as needing M10 may start once its other needs have landed and its files do not collide with an open pilot PR.
- **Lighter stage ceremony.** Expanding a 14.2 row happens in the stage's PR description, not as a ledger commit. A stage's ledger edit is its section 16 row plus section 17 lines. Desktop-only PRs run the affected Cargo checks locally and rely on hosted CI; `pnpm verify` runs only when TypeScript, scripts or shared configuration change. One review round per PR.
- **Kept without change:** the G08 data-loss checks, the OCR quality gate, the public-repository private-name denylist, the D24 guardrail and all safety rules. Elsewhere, rigor is "enough to ship a Nightly safely".
- **Shell.** GPUI stays. A Tauri or system-webview shell was considered and rejected by the owner as a compromise.

### 0.4 Assumptions the owner can veto

These were not stated by the owner. They are the defaults unless the owner says otherwise.

- **AS1.** The decision to build is made. Draft 4 asked a review board whether to fund a prototype. This ledger builds it and uses measured pass lines instead of a funding review.
- **AS2.** Optimizing the Electron pixel path (candidate B) is off the critical path. Section 3.1 lists the counters that would motivate it. It can be done separately for current users and is not needed to build the native app.
- **AS3.** Web, extension and Android stay on Vue. Nothing here commits them to GPUI. Desktop becomes a second frontend, with the recurring cost described in section 1.2.
- **AS4.** Evidence that needs hardware outside the fleet blocks Stable and wider rollout (M29), not the build or a Nightly (D24). That covers a physical Windows PC with a rotating disk and 2 to 4 GiB, an old integrated GPU, Windows ARM64 hardware with a display, a physical printer and live screen-reader sessions.
- **AS5.** The Claude provider talks to the separately installed CLI over its documented stdio interface, like the Codex and Pi providers. No Node runtime or Chromium ships in the native app. If that interface cannot preserve tool restriction, streaming, stop and resume, the bridge becomes an optional verified component downloaded when the provider is first enabled (section 12.1).
- **AS6.** Experimental native code lands on `main` under `desktop/`, unpackaged, instead of living on a long branch.
- **AS7.** The parity target is the behaviour of BASE. No intentional product changes are included. A feature that lands in Electron after work starts is ported in the stage that owns its area.
- **AS8.** The native Windows floor is Windows 10 version 1803, because GPUI needs `IDXGIFactory6`. Older Windows 10 builds keep the hosted web reader. Confirm with the import audit in M03.

### 0.5 Working rules

`AGENTS.md` already says the important part: one owner per state and lifecycle, validate only at trust boundaries, prefer deleting redundant paths over adding wrappers or guards, test observable behaviour over private call sequences. This section applies those rules to this port. Read it once before the first stage.

**W1. Port behaviour, not mechanism.** The Electron host carries preload bridges, IPC codecs, sender checks, persistence frames, scratch markers and renderer lifecycles. They exist because the work was spread over a browser process, a main process and child processes. Before porting a guard, name the concrete input or event that triggers it in the native design. If there is none, leave it behind.

**W2. Trust boundaries, each checked once.**
1. Bytes from user files, in the engine parsers.
2. Engine requests, by `serde` in the engine. Engine replies, once in the UI at the pipe: frame length, dimensions, format and generation before any upload.
3. Persisted profile files, when the store loads them.
4. OS input: paths from activation, drag, clipboard and pickers.
5. External MCP and provider messages.
6. Publication: is the document still at the revision the operation started from?

No validation between Rust modules inside the UI process.

**W3. Tests are ported as data.** Before reimplementing a TypeScript module that contains real logic (viewport geometry, store manifest transitions, the command ledger, save planning, page labels), run it over the inputs its existing tests already use and save input and output as JSON under `desktop/tests/fixtures/`. The Rust module is correct when it reproduces the file. The recorder script is throwaway and is not committed. Do not translate test files.

**W4. Acceptance is the user's outcome.** Appendix D3 lists the Electron end-to-end scenarios. Port each by its end state through a real-input session of the native app, not by its private hooks. The engine, oracle, browser and Android suites are untouched and must stay green.

**W5. When to write a new test.** For a defect actually hit. For each new protocol message (one golden and one malformed-input case). For each W3 module. For one real-app journey per stage. Otherwise no: not for error branches no real file or host can reach, not for permutations of cancellation timing.

**W6. Errors stay simple.** `?` inside a module, one error type with a code and a message at each boundary in W2. A panic in a view process ends that document's session and the UI offers reopen. No retries and no fallback chains except those a user can observe at BASE.

**W7. The shipping app stays shippable.** Every pull request passes the existing gates. Engine changes are additive. No feature flag in Electron points at native code. Nothing is cut over before the D24 guardrail holds, and only Nightly is cut over before M29. Nothing is deleted before M30.

**W8. Watch the size.** When a native module needs more Rust than the Vue and TypeScript it replaces, write two sentences in section 17 about what grew and why, then decide whether to simplify.

**W9. Keep it concrete.** A `match` over commands, not a plugin registry. One engine client, not a transport framework. No configuration for values that have one setting. No abstraction over GPUI (D03).

**W10. Settle unknowns with a number.** When a choice depends on a fact, run a short spike that prints the fact, record one line in section 17 and build for that outcome only. Tile size, plain against packed tile bytes and the packaging route are settled this way.

**W11. Performance.** Use the M01 harness, five warm runs, raw values and medians. Optimize only what misses a target in section 6.3 or is slower than the baseline. Do not build trace infrastructure that no decision needs.

**W12. Bounded verification.** A stage's "Done when" list is the binding acceptance. Sections 1–13 and 15 describe behaviour and catalogue checks. A check there binds when a stage names it by section or ID. Use the rest as design guidance for the feature at hand, and skip checks with no reachable trigger in the native design. When a reference section says something is unmeasured or open, that is a limit of the text, not a task.

**W13. Each platform in the same stage.** A stage closes when its checks pass on macOS and Linux, and on Windows within the scope of D25. A gain on one system does not offset a failure on another. Windows gets the extra performance attention at the measurement points of D25, because most users are there.

**W14. Missing hardware.** When a check needs a host the fleet lacks, do the nearest check the fleet can run, add the gap to section 18 and continue (AS4).

**W15. Report at checkpoints.** Post a short status to the owner when M03, M07, M10 and M27 close and whenever section 18 gains an item. Do not wait for a reply unless section 0.2 says stop.

### 0.6 Repository, checks and landing

| Thing | Where and how |
|---|---|
| Native UI | `desktop/` at the repository root. `desktop/Cargo.toml`, `desktop/Cargo.lock`, `desktop/rust-toolchain.toml` (1.100.0 with `clippy` and `rustfmt`). |
| Engine | `native/`, unchanged toolchain 1.92.0. New code only where a stage names it. |
| Ledger | `docs/gpui-migration.md` after M00. From then on the repository copy is the ledger. |
| Fast checks | `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings` and `cargo test` with `--manifest-path desktop/Cargo.toml`. Existing `pnpm verify` for everything else. |
| Heavy work | Start builds and tests through `agent-env run`, Linux verification through `fleet-preland`, as the shared rules require. |
| CI | Add a `desktop_native` job that runs the fast checks and a release build on Linux x64 and ARM64, macOS and Windows x64 and ARM64. Teach `scripts/ci/classify-changed-areas.mjs` that `desktop/**` selects only that job. Until then an unmatched path selects every gated job. |
| Landing | One pull request per reviewable slice, landed with `land-pr`. Several pull requests per stage are fine. |
| Evidence | Raw runs, screenshots and traces in `.devkit/gpui/<stage>/`. One result line per check in section 16. Do not commit raw evidence. |

Facts to rely on:

- GPUI 0.3.0 was published to crates.io on 9 December 2026 together with its family at the same version (`gpui_platform`, `gpui_platform_windows`, `gpui_platform_macos`, `gpui_platform_linux`, `gpui_renderer_d3d11`, `gpui_renderer_wgpu`, `gpui_macros`). `gpui` pins its internal crates with exact versions and depends on `accesskit` 0.24. Its tag pins Rust 1.100.0.
- Upstream issues [262](https://github.com/zed-industries/gpui/issues/262) (bidi and RTL layout) and [438](https://github.com/zed-industries/gpui/issues/438) (wrapped RTL lines reversed) were open on 19 December 2026. Assume the defects are present in 0.3.0 until the M03 probe says otherwise.
- `native/` crates set `warnings = "deny"`. If `desktop/` takes a path dependency on one, it is compiled by 1.100.0 and a newer lint can fail it. Fix the code so both toolchains pass. Do not relax the lint and do not bump the `native/` toolchain.
- A nested workspace does not inherit `native/Cargo.toml` patches or profiles. Repeat the `[patch.crates-io]` entries and the release profile in `desktop/Cargo.toml` for any shared dependency.
- `native/evb-engine/src/main.rs` accepts `run [job.json]` and `serve`. A third mode fits there.
- The repository is public and has a private-name denylist check. Keep private book titles, library paths and host addresses out of committed files.

### 0.7 Hosts and what each can prove

Read `~/fleet-hosts.md` before using a host. Evidence levels V0–V5 are defined in section 15.1.

| Lane | Host | Proves | Does not prove |
|---|---|---|---|
| macOS Apple Silicon | The Mac workstation. Run hidden and without taking focus, as the shared rules require. | Metal, AppKit input and menus, the AX tree, the print helper, package launch | Older supported macOS releases |
| Linux x64, X11 and Wayland | BGK through `fleet-preland --pin bgk -- bgk-visible-run --mode x11 -- COMMAND`, and again with `--mode wayland` | Real windows, input, IME, AT-SPI, portals, deb install | Old integrated graphics |
| Linux x64, second machine | Kubuntu Dell through `fleet-host run kubuntu` | A laptop GPU stack and a second distribution state | Old integrated graphics |
| Linux software rendering | VPS or BGK with Mesa lavapipe and llvmpipe | Launch and frames without a GPU | Speed on real hardware |
| Windows 11 x64 | `bgk-win11`, following "Windows checks" in `~/fleet-hosts.md`. Virtual VGA, so expect Direct3D on the software adapter. M03 logs what is selected. | Builds, functional checks, UI Automation, IME, RDP reconnect, the no-GPU path | Hardware GPU speed, rotating disk |
| Windows 10 22H2 x64, clean | `bgk-win10` through the `evb-viewer-win10-smoke` skill. Never install developer tools there. | Installed package on a consumer-clean system, missing runtimes, Cyrillic profile path | Low memory, rotating disk |
| Windows ARM64, Linux ARM64 | Hosted runners `windows-11-arm` and `ubuntu-24.04-arm` in CI | Release build, tests, headless launch smoke | Real displays, touchpads, printers |
| Everything else | None | Nothing | Goes to section 18 |

The Intel iMac runs macOS 13, below the supported floor. Do not use it for the candidate.

### 0.8 How to work a stage

1. Read the stage in section 14 and the reference sections it cites. Read section 0.5 again if it has been a while.
2. Settle the stage's unknowns with spikes (W10) before building.
3. Build the smallest thing that meets "Done when". Record goldens from the TypeScript you are replacing (W3).
4. Run the stage's checks on every lane it names. Verify the user-visible flow in a hidden real-app session with real input, as `AGENTS.md` requires.
5. Land it. Fill the stage's row in section 16, add decisions to section 17 and gaps to section 18 in the same pull request.
6. Start the next stage whose "Needs" are met.

Stage state is one of `OPEN`, `ACTIVE`, `DONE`, `BLOCKED` (with the stop condition) or `DROPPED` (with the successor). Do not renumber stages.

Order: M00 first. Then M01 and M02 side by side. M03, then M04. M05, M06 and M09 can overlap after M04. M08 follows M05. M07 needs M01, M05 and M06. M10 closes the pilot. After M10 follow the "Needs" column.

## 1. Outcomes and scope

**What gets built first.** Build one native reader with a real document session on Windows, macOS and Linux from the outset. Give it a small, explicit memory allowance, both PDF and DjVu, real keyboard and pointer input, one difficult multilingual edit, a way to save safely to a copy, and enough instrumentation to compare it to the existing viewer. Retain the production Electron build as the reference and recovery option. M10 closes this pilot. At that point a document copy can round-trip, but reverse profile recovery is still unproved. U2–U3 in M26 and the M27 packet come before any installed trial at M28.

A tiny blank window proves little for a user who already has Word and a browser open. The decisive experience starts with double-clicking a large scan, reading its first real page, jumping to a distant folio, selecting a line, annotating it and reopening the expected file. It includes cancelling an expensive operation without losing the draft. It ends with the same book, reading position and annotations after an application update. A benchmark that measures only toolkit initialization answers a much smaller question.

### 1.1 Outcomes in priority order

1. Preserve documents and user work. Never silently publish stale bytes, lose an acknowledged edit, overwrite an externally changed or protected original, reveal private material or substitute the wrong document. No performance gain trades against this.
2. Preserve OCR, text, layout, navigation and export fidelity. A scan can look perfect while its text layer, reading order or destination map is wrong.
3. Make ordinary reading affordable. Bound process-tree memory, peak allocations, disk reads and writes, and time to correct visible content under pressure. The slowest supported machine must remain operable without flags or graphics troubleshooting.
4. Reduce download, installation, startup and update costs. Measure the delivered product including all required languages, helpers, fonts, acknowledgements and optional feature delivery.
5. Reduce the number of places that decide the same fact. Assign one owner to each state transition. Keep independent comparison tools and tests even when the code under test converges.
6. Preserve desktop breadth and accessibility. Maintain web, extension and Android releases throughout. This document does not commit any of them to GPUI.

### 1.2 What the proposal would replace

| Existing responsibility | Proposed disposition | What must survive |
|---|---|---|
| Electron window host, preload, menu and renderer processes | Replace on desktop in stages | OS startup and activation, real menus and dialogs, per-window isolation, native input, file grants, failure containment |
| Vue views, stores and desktop composables | Rebuild visible desktop controls in GPUI and port document semantics into toolkit-independent Rust | Focus, interaction, localization, recovery, access technology, shared-document behaviour |
| Document processing and codecs | Reuse pinned Rust code and its current oracles | Exact operation choices, model files, rendering policy, annotations and metadata |
| Desktop pixel handoff | Compare a bounded in-memory bridge with the existing file-based job path | Display-list quality, revision fences, cancellation, pressure limits, crash isolation |
| Background worker farm | Keep isolated execution for high-cost or hazardous work | Cancellation, checkpoint reuse, child cleanup, bounded concurrency, output validation |
| Packaging and update host | Replace Electron-specific runtime logic while making legacy clients eligible for a safe upgrade | Identity, file associations, channels, health markers, signing policy, Store ownership |
| Assistant and external MCP | Keep both opt-ins and provider behaviours, change transport host where required | Existing configurations, credentials, scoped access, streaming, interruption, disablement |
| Shared libraries, browser UI and tests | Preserve every remaining consumer. Migrate shared pure logic only with a real second binding and differential tests | Browser and extension compatibility, Android foreground jobs and UI, independent acceptance criteria |

**Ongoing cost.** This proposal creates a second implementation of the interaction layer for desktop while Vue continues to serve the other clients. Count both sets of keyboard bindings, editor behaviour, accessibility adapters, translations, UI regressions, test runners and releases. Browser OPFS and native filesystem persistence have distinct permission, atomicity and recovery rules. Keep common revision and history semantics testable with the same event sequences and final files. A single writer per session prevents conflicting updates. It does not reduce the number of frontends that maintainers must change.

### 1.3 Scope decisions D01 to D07

- **D01 · scope.** Windows 10/11, macOS and Linux are required throughout development. Implement each feature once where behaviour is shared and supply the platform-specific integration in the same milestone. Preserve the OS and architecture matrix in section 4.2. Windows 7/8 and 32-bit Windows remain outside the desktop matrix.
- **D02 · adoption.** GPUI is the toolkit (D08). It gets no presumption of success from Zed, framework demos, repository popularity or model consensus. The M03 gate and the kill criteria of section 15.4 decide whether it stays.
- **D03 · architecture.** Prefer a Rust application core with typed inputs and effects, a thin GPUI presentation layer and explicit OS services. Share document behaviour where a second consumer exists. Avoid a general-purpose UI abstraction over GPUI.
- **D04 · rollout.** Build beside the shipping app under an isolated development identity. Never run two owners of the same writable profile. Require a tested higher-version fallback under the same channel trust policy as the forward build. See section 13.1 for Windows enrollment.
- **D05 · alternatives.** The shipped Electron app is the measured baseline. A better Electron pixel transport is separate work (AS2). If GPUI cannot meet a hard device or accessibility requirement, the fallback is the same core behind a small alternate desktop front end, candidate F. Switching to it is the owner's decision.
- **D06 · full desktop.** The proposed destination removes the Electron and browser renderer requirement from desktop. A JS-based optional provider bridge, OS print helper and external provider CLIs are explicit exceptions requiring decisions. A Rust codebase percentage is not an acceptance test.
- **D07 · product fidelity.** Test workflows through their observable results. Every intentional product change gets its own before/after case and decision. A stricter test can expose an existing problem. Record that separately from a regression.

## 2. Evidence register and baseline reconstruction

### 2.1 Reading rules

**Source** means a behaviour or interface exists in the pinned tree. **Observed** denotes a previous execution on a named configuration. **Reported** denotes an experiment described in the supplied raw review that has not been independently repeated here. **Proposed** applies to all new architecture, targets and tests unless otherwise labelled. **Open** marks a choice or result that requires evidence. A link to a test identifies an existing witness, never a passing result for the candidate. Section 0.3 settles every item this text calls proposed or open. Where the two differ, section 0 wins.

The supplied review was `EVB-Viewer-GPUI-Rewrite-Raw-Review.md`, SHA-256 `774cabbcf28f2efe3f6447b9e14b733eda1a1296666f9577e5b424a992e7b20d`. Its 15 reports concern [66591483b410](https://github.com/evb0110/evb-viewer/tree/66591483b410ba188be21d84338e35e406684574). Report IDs and line ranges refer to that file. The relevant results and limitations are included here so you can work without the attachment. Multiple reports share source pins, fixtures and infrastructure. They are not 15 independent performance measurements.

| Reference | Carry forward | Critical limitation or follow-up |
|---|---|---|
| R01 lines 38–135 | The previous compute migration removed roughly 130k net product lines in its comparison. Projection of current page already has testable tie and partial-visibility rules. | Product counts include contracts and translations. Port effort does not scale linearly with source length. Rebaseline navigation after the later changes. |
| R02 147–222 | Native embedding exercised on Linux, existing EVB appearance hooks and a positional file interface. Raw reader and application operation differ on unsaved edits. | A Linux rlib probe says nothing about a Windows GPUI application link or frame. |
| R03 235–305 | Registry, Git main, Zed and mobile branches are different API snapshots. A concrete compiler incompatibility exists. | Reproduce the combined dependency graph and platform toolchain before budgeting the port. |
| R04 320–386 | CPU tiles, texture allocation, BGRA control, rotated stitching, DjVu crop results. | Mesa software readback is not a native EVB frame. Small rectangles can still require whole-page decode. |
| R05 399–474 | Separate release and same-engine controls. First correct page, repeated rendering and presentation are distinct measurements. | Node/Linux WASM timings and a diagnostic video do not predict Windows performance. |
| R06 487–544 | 28 page/rotation combinations, 200 selection occurrences and 248 browser rectangles across mixed scripts reported. | Search offsets, selectable geometry and saved highlight shapes have separate meanings. |
| R07 557–633 | A tagged PDF, actual browser accessibility projection, keyboard behaviour and GPUI AccessKit constraints were examined. | Test real platform screen readers. Toolkit presence cannot establish document semantics. |
| R08 650–720 | Distinguish working document, visual tab and window owner. Separate prepared print data from OS delivery. | Dialog and spooler handoff remain platform tests. |
| R09 733–808 | A mixed-script note persisted across edit, saved undo and saved redo with unrelated fields preserved. | The harness still supplied TypeScript intent, history and publication. |
| R10 821–862 | Two unmerged Android backends had different capabilities. | Neither is evidence for desktop. This does not evaluate the separate community mobile project. |
| R11 875–940 | Android job journal, result acknowledgement and document grants have independent lifetimes. | Keep the shared contracts compatible. No Android redesign belongs in this plan. |
| R12 953–1044 | Alternative phone stacks were examined at touch, keyboard and build boundaries. | Desktop selection should not wait on an unproven common mobile widget stack. |
| R13 1059–1114 | Stored PDF opening destination, personal position and draft restoration have different owners. | Retaining web means preserving storage, locks, file handles, extension CSP and clients. |
| R14 1131–1205 | Installed executable paths, legacy MCP configuration, payload sizes, current release channels and runtime dependencies are observable products. | Linux package measurements are not Windows installer figures. Recheck current publisher state at release. |
| R15 1270–1344 | Identical OCR pixels and words can export different DOCX structure. Tile packing varies dramatically by content. | Neither controlled job proves a speedup. Preserve differential controls through the whole migration. |

### 2.2 Use three baselines

| Label | Pin | Question |
|---|---|---|
| REL | [Stable 0.1.627](https://github.com/evb0110/evb-viewer/releases/tag/v0.1.627), [c6321444a2](https://github.com/evb0110/evb-viewer/tree/c6321444a2207dc4bd948cb8485f358d2fbe6645), published 19 December 2026 at 08:25 UTC, PDF package 0.1.5 | Current upgrade source when draft 2 was prepared. Refresh Stable before a channel trial in M26. Retain [0.1.626](https://github.com/evb0110/evb-viewer/releases/tag/v0.1.626) at `773b8a1159` as an older upgrade control with JS PDF package 0.1.4. |
| N9 | [0.1.627-nightly.20261219.9](https://github.com/evb0110/evb-viewer/releases/tag/v0.1.627-nightly.20261219.9), `66591483b410`, PDF package 0.1.5 | Reproduces the reported native job and installer evidence. |
| BASE | `0d75f5d0235c` in this document. Rebuild the reference shell and experimental implementation from an identical pinned core at each formal comparison. | What is attributable to the shell, viewport or transport change? |

REL already includes the DjVu visible-page and page-count changes after N9. Keep its measurements separate from both N9 and BASE. Between N9 and BASE, [the source delta](https://github.com/evb0110/evb-viewer/compare/66591483b410ba188be21d84338e35e406684574...0d75f5d0235cbd3424521bf6a9c93b075cba3464) includes DjVu visible-page scheduling, developer instrumentation removal, Android update changes, browser worker and PDF detail scheduling changes, and a navigation shift correction. The native source subtree was unchanged across these pins. The newer viewport avoids some small-page detail work and changes the concurrency ceiling. A recorded N9 scroll trace alone cannot stand in for BASE. See [createPdfDetailRaster.ts L30](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/app/modules/pdf-viewer/runtime/sessions/createPdfDetailRaster.ts#L30) and [pdfDocumentSession.ts L1036](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/app/modules/pdf-viewer/runtime/sessions/pdfDocumentSession.ts#L1036).

### 2.3 Measured package inventory

**Observed previously.** Windows x64 N9 NSIS download `150,694,647` bytes, SHA-256 `adf17803b1b6b10e05409dbd043e3059fedd1743b278f96aee4f91bf83cea78b`. Its `$PLUGINSDIR/app-64.7z` is 150,015,773 bytes. The archive is non-solid, so its 59 file entries have separately attributable compressed sizes. Values below exclude the 7z header, outer installer and future update overhead.

| Group by path | Compressed bytes | Extracted file bytes |
|---|---:|---:|
| Branded Electron executable and runtime files outside `resources/`, including locales, GPU support and licenses | 112,596,525 | 341,861,772 |
| `resources/evb-engine/` including runtime DLL | 15,882,976 | 51,306,344 |
| `resources/tesseract/` English and Russian | 13,172,817 | 18,987,489 |
| `resources/app.asar` | 4,590,360 | 15,116,699 |
| `resources/app.asar.unpacked/` | 3,470,603 | 11,819,614 |
| Windows job launcher | 159,607 | 415,592 |
| Other resources | 141,302 | 252,519 |
| **Sum** | **150,014,190** | **439,760,029** |

The runtime group accounts for approximately 75% of inner compressed file bytes. Engine plus bundled models already cost 29,055,793 compressed bytes. A 50,000,000-byte installer leaves roughly 20.94 MB for all remaining content if these two groups compress identically. Linking a second copy of the reader, codecs or OCR engine into the UI could consume much of that. Measure duplicates by symbols, dependency tree and package entries. Changing compression, dynamic linking, signing or provider delivery changes the arithmetic. Installed blocks, first-run cache and working set are different metrics.

**Working-base note.** Since BASE, installers ship no OCR model: every language, English and Russian included, downloads on demand ([#2508](https://github.com/evb0110/evb-viewer/pull/2508)). The `resources/tesseract/` row and the 29,055,793-byte figure describe N9 only.

**Working base, measured in M00.** [Stable 0.1.629](https://github.com/evb0110/evb-viewer/releases/tag/v0.1.629) was built from the working base `093a7b76b8` (section 16). Its Windows x64 NSIS download is `137,560,711` bytes, SHA-256 `f13bca9c461d93a7f18e04cc8b82fd582f403e59fde0b9972853c46acfa46ec9`, matching the release `SHA256SUMS`. Its `$PLUGINSDIR/app-64.7z` is 136,881,907 bytes with a 1,518-byte header, non-solid, 57 file entries in 57 blocks. The groups above measure: runtime 112,596,578 compressed and 341,861,772 extracted, `resources/evb-engine/` 15,884,913 and 51,340,136, `resources/tesseract/` absent, `resources/app.asar` 4,621,227 and 15,141,109, `resources/app.asar.unpacked/` 3,476,804 and 11,842,041, Windows job launcher 159,601 and 415,592, other resources 141,266 and 252,419. The sum is 136,880,389 compressed and 420,853,069 extracted. The runtime is about 82% of inner compressed file bytes. The engine alone costs 15,884,913 compressed bytes, and with the observed 678,804-byte outer overhead it leaves 33,436,283 bytes of a 50,000,000-byte installer for everything else (section 6.3).

To reproduce, verify the named release digest before reading the archive, list the NSIS payload, extract just the embedded 7z into private scratch, verify its solid flag and file count, sum file rows by the prefixes above, and compare with the release payload manifest. Do not execute a downloaded installer during this audit. Repeat for each candidate architecture with its native packaging tool. Record total download, on-disk tree after install, first-use additions and a genuine update from a prior version.

### 2.4 Exact tile evidence and reproduction

**Observed previously on macOS arm64, installed N9 engine in CLI mode.** Each trial used a new scratch directory and process. Render the same page twice with `pixelRuns` omitted and enabled, then expand packed output. The following totals sum full requested rectangles over the indicated pages. All 21 pairs matched byte-for-byte after expansion. Non-white content was checked. Each row uses a fixed rectangle for every page in its range. These measurements include any out-of-page pixels and omit any clipped page area.

| File and page range | Width × height at scale | Raw bytes | Returned bytes with packing allowed |
|---|---|---:|---:|
| Nöldeke 1880, 1–4 | 340×500 at 0.5 | 2,720,000 | 2,710,764 |
| Same | 680×1000 at 1 | 10,880,000 | 10,811,028 |
| Same | 1360×2000 at 2 | 43,520,000 | 41,921,592 |
| Reckendorf 1895, 1–2 | 298×421 at 0.5 | 1,003,664 | 997,444 |
| Same | 595×842 at 1 | 4,007,920 | 3,904,040 |
| Same | 1190×1684 at 2 | 16,031,680 | 14,790,980 |
| Typeset and photo, 1 | 306×396 at 0.5 | 484,704 | 32,260 |
| Same | 612×792 at 1 | 1,938,816 | 114,276 |
| Same | 1224×1584 at 2 | 7,755,264 | 420,648 |

**Geometry check on BASE.** Read each pinned PDF in page-tree order with `pdfinfo -box -f 1 -l 4`, limiting the last page to the fixture length. All listed pages have zero rotation, origin (0,0) and matching CropBox and MediaBox. Use the table dimensions literally for reproduction, including the rounded half scale. Do not derive the request from the page size.

| Fixture and one-based pages | Width × height in points | Coverage with the stated matrix |
|---|---:|---|
| Nöldeke 1 and 3 | 672 × 993.60 | Extra width and height. At half scale there are 4 extra columns and 3.2 rows beyond the page in continuous coordinates. |
| Nöldeke 2 and 4 | 672 × 1008 | At half scale the top 4 rows are clipped and 4 extra columns appear at right. At double scale both differences are 16 pixels. |
| Reckendorf 1 | 595.32 × 842.34 | At scale 1 the rectangle is short by 0.32 horizontally and 0.34 vertically. Half scale rounds width up. |
| Reckendorf 2 | 598.24 × 844.68 | At scale 1 the rightmost 3.24 and top 2.68 units fall outside this request. |
| Typeset and photo 1 | 612 × 792 | Exact at the three scales. |

For origin zero the transformation gives `x′ = scale × x` and `y′ = height − scale × y`. Excess page height maps above row zero. White margins can improve packing and clipping changes the sample. For a separate full-coverage control, round each scaled page extent outward, keep fractional edges and compare the four corners. Store those results independently. This second series has not run.

Use the files in appendix C. Send one newline-terminated request to `evb-engine run`. Substitute actual absolute paths, page number, width, height and `[scale,0,0,-scale,0,height]`. Only use these matrices for this controlled unrotated comparison. A real viewport also handles crop origin, rotation, PDF user space and monitor scaling.

```json
{"inputs":["/absolute/test-copy.pdf"],"scratch":"/absolute/private-empty-directory","job":{"kind":"pdf-operation","options":{"operation":"renderPageTile","pages":[1],"payload":{"width":340,"height":500,"matrix":[0.5,0,0,-0.5,0,500],"opaque":true,"slice":{"intent":"display"},"revision":"test","pixelRuns":true}}}}
```

Read the result's relative file within scratch. Check size against `report.bytes`. Decode only when `report.data` says `rgba-rle`. Positive little-endian signed counts precede literal pixels, negative counts repeat one RGBA value, zero is invalid. Reject truncated or oversized streams, cap decoded length at `4 × width × height` with checked arithmetic and require exact exhaustion. See [tile_runs.rs](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/native/pdf-page-ops/src/tile_runs.rs). Nöldeke pages 1 and 2 at half scale gave 675,228 and 679,952 bytes. Those individually reproduce R15. The second page saved just 48 bytes.

**Interpretation.** At scale 2 these fixed scan rectangles return about 92–96% of raw bytes through this operation. The control sends about 5%. This is grounds to measure the handoff. The probe measures output lengths only. Physical disk transfers, route frequency, frame time and memory use remain open. The display-list path can bypass a full-page tile. Count the actual path mix before attributing any benefit.

### 2.5 Live edits are a gate on the choice of renderer

A second observed N9 experiment kept one `evb-engine serve` process alive. Generate a 128 pt square PDF with a blank content stream, a visible `/FreeText` annotation at object 5 generation 0, rectangle [10 10 74 74], print flag 4 and a normal Form appearance painting a solid 64×64 blue square. Render with [1,0,0,-1,0,128] and display intent. Keep the input file and revision unchanged. Add `{"edits":{"documents":[],"entries":[{"action":"delete","id":"5R"}]}}` inside the slice, then remove the edits.

| Step | Blue pixels | White pixels |
|---|---:|---:|
| Initial | 4,096 | 12,288 |
| Pending deletion | 0 | 16,384 |
| Deletion reverted | 4,096 | 12,288 |

The input remained byte-identical. R02 separately reports that passing the edit to the plain companion reader rejected an unknown field. Preserve the EVB appearance hooks and include unsaved edit identity in all cache and request keys. Repeating this in the actual native window, with undo, save, reload and two linked views, is still required.

## 3. Architecture and ownership decisions

### 3.1 Follow one request through the current product

1. The app opens an admitted file or snapshot. The path-backed PDF branch obtains a pinned revision and requests viewer metadata and tiles through file capabilities. A Blob can follow the browser route. See [pdfDocumentSource.ts L490-L546](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/app/modules/pdf-viewer/engine/pdf-document-source/pdfDocumentSource.ts#L490-L546).
2. The current painter can replay a bounded display list with admitted decoded images on Canvas. It declines unsupported inputs or excessive decoding and delegates to raster rendering. Some images come through their own native decode operation. Inspect [createPdfPagePainter.ts L143-L228](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/app/modules/pdf-viewer/runtime/rendering/createPdfPagePainter.ts#L143-L228) and [createPdfPagePainter.ts L281-L333](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/app/modules/pdf-viewer/runtime/rendering/createPdfPagePainter.ts#L281-L333) before claiming how many pixels use each path.
3. A path-backed opaque display tile can request packing. The host sends a file-backed job, reads the result, verifies expected lengths or encoding, and removes the temporary output. See [nativePdfMetadata.ts L337-L406](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/electron/features/documents/main/nativePdfMetadata.ts#L337-L406) and [engine.ts L23-L112](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/electron/engine.ts#L23-L112). Keep the shipped process selection and cancellation policy for A. Neither a permanently warm worker nor a new process per frame reproduces it.
4. The Rust file operation uses an EVB viewer slice and retains a prepared page under specific desktop conditions. Its current thread-local cache holds one entry and depends on a source key, modification time, length, revision, page and options. Large rectangles can be rendered in overlapping strips. See [file_request.rs L263-L381](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/native/pdf-page-ops/src/file_request.rs#L263-L381). The host publishes a visible frame only if its request still belongs to the view.
5. Text selection, geometry, annotations, search results and editing overlays depend on additional layers. A framebuffer alone cannot serve as a document. Save and recovery also have independent actors in [annotationApplication.ts](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/app/modules/pdf-viewer/annotations/annotationApplication.ts), [manifest.ts](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/packages/document-store/manifest.ts) and [workspaceCheckpointStore.ts](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/electron/workspaceCheckpointStore.ts).

The earlier [migration ledger at this revision](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/docs/rust-migration.md) documents intent and history. Where a general statement such as D9 and a reachable implementation differ, trace the actual request. The read path is mixed.

**Where the Electron read path spends time.** This table matters only if the owner asks for the Electron optimization, candidate B (AS2). M01 does not collect these counters. Follow each activation through the actual route. Section 2.4 bounds one kind of returned payload. It cannot rank the costs below.

| Decision point | Shipped behaviour at BASE | Counters for candidate B |
|---|---|---|
| Request overlap | [pdfDocumentSession.ts L1034-L1040](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/app/modules/pdf-viewer/runtime/sessions/pdfDocumentSession.ts#L1034-L1040) caps the relevant queue at three with a [performanceProfile.ts L325-L332](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/app/utils/performanceProfile.ts#L325-L332) low-CPU setting of one. Image decode has a separate [createPdfPagePainter.ts L210-L223](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/app/modules/pdf-viewer/runtime/rendering/createPdfPagePainter.ts#L210-L223) limit. | Actual outstanding requests by operation and process, queue waits, visibility and profile. Do not infer three simultaneous child launches from either ceiling. |
| Engine selection | [engine.ts L121-L131](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/electron/engine.ts#L121-L131) has one shared serve slot for eligible short work. A busy slot yields a fresh one-shot run with an empty prepared-page cache. Other job classes and explicitly dedicated children are distinct. | PID and generation, new serve, serve reuse, busy spill, mandated one-shot, exclusive child, spawn to first reply, first request and subsequent requests. |
| Abort and retirement | [nativePdfMetadata.ts L126-L145](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/electron/features/documents/main/nativePdfMetadata.ts#L126-L145) and [nativePdfMetadata.ts L359-L385](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/electron/features/documents/main/nativePdfMetadata.ts#L359-L385) propagate a signal. [engine.ts L39-L49](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/electron/engine.ts#L39-L49) and [engine.ts L75-L100](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/electron/engine.ts#L75-L100) stop an executing child on abort. A warm process can also retire after 30 seconds idle. | Separate cancellation before dispatch from in-flight stop. Log termination confirmation, lost cache, next spawn and preparation, idle retirement and unexpected exit. Test rapid reversal, sender death and a quiet interval. |
| Scratch | Without supplied scratch, [engine.ts L158-L182](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/electron/engine.ts#L158-L182) enters [managedScratchTemp.ts L410-L446](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/electron/utils/managedScratchTemp.ts#L410-L446) with [managedScratchTemp.ts L59-L83](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/electron/utils/managedScratchTemp.ts#L59-L83) directory checks, creation and marker write. [lib.rs L174-L196](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/native/evb-engine/src/lib.rs#L174-L196) selects a job directory such as `result` or `djvu-read` and [files.rs L24-L36](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/native/evb-engine/src/files.rs#L24-L36) prepares it. | Separate caller-supplied and managed scopes, directory and marker operations, result checks, immediate and deferred cleanup, duration, logical bytes and physical I/O. An output of `null` skips the output move. Charge result rename, read and deletion only where performed. |
| Prepared page | Reuse requires a matching key on the same worker thread. A warm PID can miss. | Key eligibility, hit, miss reason, prepare time, edit size, strip and sink bytes, copies, retained bytes after close. Use instrumented builds beside an untouched timing control. |

Run serial, simultaneous and aborted requests with identical page identity. Correlate worker and storage events to the frame that waited for them. Sum overlapping elapsed times only for resource accounting. For user latency reconstruct the critical path.

### 3.2 Target topology

```text
OS events / file associations / assistive actions / keyboard / menus
                          │
                    GPUI window(s)          OS integration adapters
                 paint + input + focus       picker / print / updater
                          │                           │
              typed commands and projections          │
                          ▼                           ▼
              single desktop application coordinator
             ┌────────────┼─────────────┬────────────────┐
       workspace       document       host storage    scoped services
       views/tabs      sessions       journal/grants   MCP / providers
             │             │               │
           view plans   immutable render inputs and job snapshots
             │             │               │
       bounded scheduler   │        isolated evb-engine jobs
             │             │         private paths and reports
       render worker(s) ◄──┘               │
             │                     validate + commit authority
       CPU raster lease                     │
             ▼                        document session
       GPU upload / visible generation / retirement
```

The diagram assigns ownership. Several responsibilities can live in one crate. Start in a small desktop workspace outside the existing engine workspace (D11). Keep UI-specific code in a desktop package. Extract a library when at least one non-GPUI test client or second platform needs a stable boundary. No parallel implementation of document serialization is planned.

| ID | Sole decision owner | Owns | Must not own |
|---|---|---|---|
| O1 | Application coordinator | Lifetimes, activation ordering, process-wide resources, quit and update admission, global command arbitration | PDF data or per-view scroll calculations |
| O2 | Workspace | Window, pane, split, tab and view topology, focus, view history, transfer claims | Mutation history of a shared document |
| O3 | Document session | Working revision, pending semantic edits, document history, dirty frontier, subscriptions, page mapping | GPU texture lifetime or OS authorization |
| O4 | Storage coordinator | Revision files, grants, witnesses, leases, durable manifests, publication and recovery | Whether a control looks enabled or a selection is painted |
| O5 | Viewport planner | Geometry, anchored layout, visible set, raster key, detail and speculative priority | File mutation or authoritative current revision |
| O6 | Resource scheduler | Aggregate byte reservations, pressure, worker admission, cancellation and retirement accounting | Content interpretation or permission escalation |
| O7 | Renderer adapter | Pixel format conversion, uploads, textures, paint ordering, device recovery and present trace | Text semantics, history, persistence or original paths |
| O8 | Processing supervisor | Engine processes, job attempts, scratch, progress, checkpoints, cancellation and result leases | Publishing to user destinations |
| O9 | Text and annotation domain within O3 | Source mappings, hit projection, semantic edit actions, appearances, save frontier | Platform focus, keyboard dispatch or device-state persistence |
| O10 | Platform services | Native dialogs, file associations, print, launch, clipboard, accessibility adapters, secure storage and channel integration | An alternate document store |
| O11 | Integration coordinator | External MCP and assistant providers, permissions, scopes, protocol adapters and shutdown | Ambient access to every open file or bypass of normal mutation commands |
| O12 | Distribution owner | Packaging, compatible update metadata, verification, health markers and staged rollout | Updating over unresolved saves or accepting an incompatible profile |

### 3.3 Identity and concurrency contract

Use opaque identifiers for authority. Paths, page indices and the active window can all change during a request. Proposed types below describe relationships. The reviewed implementation may reuse existing IDs instead of introducing names.

| Identity | Scope and change rule | Test that exposes a wrong implementation |
|---|---|---|
| Source grant | Operation, purpose, source identity and lifetime. Revalidate at a privilege or file boundary. | Alias to a protected original, external replacement, renamed folder or drag from another app |
| Document ID | One working copy shared by views that intentionally link. Two independent copies of the same file can differ. | Two equal basenames, linked tab in another window, independently opened snapshot |
| Durable revision | Immutable file prefix plus verified identity, stable for the lifetime of a read lease. | Concurrent append, undo to previous bytes, reload after external save |
| Edit frontier | Monotonic semantic transaction sequence within a session, plus saved point and drafts. | Edit B after Save captured A. A completes, B must remain dirty. |
| Text identity | Reuse across proven text-preserving edits only. Invalidate when normalization, OCR, page mapping or extraction can change. | Search with a late stale hit after reorder or OCR |
| Page identity | Mapping between old and new pages plus stable source/object identity where available. Display index and printed label are derived. | Two pages labelled i, inserted cover, removed chapter, spread split |
| Window, pane, tab, view | Topology and individual view state. Focus changes do not grant mutation authority. | Move a dirty tab across monitors mid-render, close a linked view while saving |
| View generation | Monotonic per-view plan generation and separate graphics-device generation. | Zoom reverse with late old tile, display disconnect or driver reset |
| Job and attempt | Immutable operation ID, attempt, input revision, policy/model fingerprint and owned scratch. | Delayed progress from a cancelled retry, reboot, duplicate completion |
| Transfer or publication token | Exactly one claimant per handoff or file commit. | Destination fails between acknowledgement and source release |
| Provider scope | Instance, session, window, tab, document and revision, checked again at effect time. | Outstanding command lands after user switches books or receiver closes |

Proposed rule for cross-thread messages. Enqueue immutable work after reserving capacity. Capture revision and intent before leaving the application thread. Workers never mutate GPUI entities. Return a result with its identity, cost, success or structured failure and release action. On the owning thread, check liveness and compatibility before delivering. A superseded job still owes its lease release. Distinguish a stale result from corruption and from user cancellation. Only the coordinator can publish a new document state. Never hold a store lock while waiting on a callback into a window, an OS dialog or a provider.

### 3.4 Which process should render?

**Settled by D09 and D19.** E is built: one supervised `evb-engine view` process per open document with bounded framed copies over pipes, and separate engine processes for durable jobs. A is the baseline. B, C, D and F are described below as vocabulary. None is built unless section 15.4 calls for it. The choice of process boundary changes crash containment, memory duplication, cancellation granularity and installer size together.

| Candidate | Mechanism | What it isolates | Failure that eliminates it |
|---|---|---|---|
| A | Existing Electron, native stage and IPC, current display-list fast path | Real current experience | None. Reference only. |
| B | Same Electron shell and production routes, with independently switchable worker, scratch and transfer changes below | Improvement achievable without replacing the UI | A replay can diagnose costs. Only a working application build can compete for the product decision. |
| C | GPUI displays a deterministic replay of BASE requests with a frozen byte stream plus a real re-render variant | GPU upload, allocation, scheduling, copies and present cost | Wrong colour, seams, unstable frame times or unbounded residency |
| D | GPUI directly invokes the EVB file request executor on bounded worker threads | Minimum handoff with live edit fidelity | A malformed file can terminate all sessions without recovery, uncontrolled memory, unacceptable duplicate binary or inability to contain unsafe dependencies |
| E | GPUI with an isolated viewer worker and bounded framed transfers plus a separate job supervisor | Crash isolation and cancellation at measured transfer cost | Stale slot reuse, unbounded data, expensive duplicate working sets, unacceptable installation or cold launch cost |
| F | Same native application model with another renderer or OS toolkit, limited to one representative screen | Whether the remaining obstacle is GPUI | Run only on a named failure. No second full product under construction by default. |

**B experiments, only if the owner asks (AS2).** Independently test the change most strongly supported by the trace. Record the A/B result even if GPUI stops at M03. Rank these options by measured cost on each host. B1 uses a bounded warm pool with same-page affinity, one active request per child, backpressure and confirmed retirement. Begin with one slot under pressure and test two where admitted. B2 removes per-request scratch for explicitly report-only reads through a new read protocol on both sides. Preserve grants, byte limits and cancellation. An unexpected output is an error. B3 replaces staged preview bytes with a bounded framed pipe and keeps the same display-list routing. Keep checkpointed and durable file jobs unchanged. Isolate each selected change. Combine only demonstrated wins. A single working improvement can be B. Validate every result against A. Freeze the strongest safe integrated B on screening data before confirmation. Publish all configurations and the selection rule. If B cannot be built, leave attribution open.

**Matched comparisons.** Supply the same engine patches to B and E when testing a shared optimization. Compare A with B for process and transport savings, B with E for the remaining product difference, and, if warranted, D with E for isolation. C measures presentation with recorded inputs. It cannot stand in for an installed reader. If E and B choose different render paths, report that whole-product difference and run the forced-route control in section 5.2 before attributing any share to GPUI.

Do not call a stage file a physical HDD write without a trace. A process-isolated memory mapping can incur faults and copies. A worker thread can retain allocator high-water memory. Run D only if E shows material transfer overhead or cannot meet a target. Match render requests and content checks. Prefer E when experience and resource use are comparable. If D wins materially, review its document trust boundary, crash-recovery and failure-injection evidence before accepting it.

Start E with bounded framed copies. Use shared slots only if a transfer bottleneck survives measurement. If selected, allocate a small fixed number of slots. Negotiate protocol version and maximum pixel size on connection. The worker may write only an assigned vacant slot. The reader checks slot generation, request ID, byte length, dimensions, stride, format and bounds before accepting. A slot moves through free → writing → ready → borrowed → free. A cancelled draw cannot free storage retained by the GPU. A dead worker invalidates its epoch. Map only bounded regions, avoid arbitrary handles from an untrusted document, and use ordinary bounded copies if a shared buffer cannot be safely sealed. Cross-process transfer and zero-copy presentation are separate claims.

### 3.5 Smallest implementation that can disprove the design

The paths below are the pilot's module names (D11). None exists yet. They live in `desktop/` in the same source tree so a single revision describes the comparison. Preserve production builds, names and installers. Prefer extending a verified existing owner over introducing a second abstraction.

| Proposed pilot unit | First contribution | Explicit exclusion |
|---|---|---|
| `desktop/Cargo.toml` and lock | One reproducible workspace, pinned compatible compiler and GPUI family, release profile and approved dependency sources | No silent updates to current native workspace or client lockfiles |
| `desktop/src/application.rs` | Own process, windows, single-instance events, quit and bounded queues | No general service container or replicated document data |
| `desktop/src/session.rs` | Typed intent, durable revision, independent view IDs, save frontier and deterministic output observations | No GPUI handles, device events or platform paths as identity |
| `desktop/src/viewport.rs` | Pure transform and admission plan, visible pages, anchor and tile demand | No execution, blocking I/O or permission decisions |
| `native/evb-engine/src/view.rs` | The `view` mode of M04: the existing EVB file executor behind a bounded reply sink | No independent PDF parser, annotation translator or pixel codec |
| `desktop/src/engine.rs` | Spawn, request lines, reply frames and kill for `run` and `view` processes. One reply check at the pipe. | No document parsing or pixel decoding in the UI process |
| `desktop/src/presenter.rs` | Frame generation, GPUI image and overlay lifecycle, semantic nodes, retirement trace | No direct storage mutations or new job scheduler |
| `desktop/src/platform/` | File grants, activation, presentation clocks, IME, safe paths and early print proof per platform | No generalized abstraction until platform semantics are understood |
| `desktop/tests/` | Deterministic planner, contract readback, replay, fault injection and OS automation entry points | No test-only bypass of user-facing decisions in an acceptance run |

Inside the engine's `view` mode, call `FileRequestRunner::new(host).execute(request)` at [file_request.rs L151-L182](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/native/pdf-page-ops/src/file_request.rs#L151-L182). A request-scoped runner has a mutable sink length through interior mutability. Instantiate it for the request on its worker, share only the required protected data through cloned I/O handles and return the result to the coordinator. Keep live preview reads separate from the path-based job protocol [lib.rs L284](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/native/evb-engine/src/lib.rs#L284). Scope the new sink to rendering. General saved outputs must remain durable. If a moving dependency changes either interface, record its replacement against the pinned contract.

```text
open or replan
  take a read lease covering the exact revision prefix and a snapshot of edits
  compute device rectangle and checked upper bound for source, scratch and output
  reserve capacity, or request a smaller region / defer speculation
  choose the matching worker epoch, attach each interested view and generation to one demand per raster key

worker
  verify source and destination limits at entry
  supply source_len, source_read and a bounded offset-addressable sink
  execute EVB RenderPageTile with one-based page and complete slice payload
  validate report, encoding, complete coverage and actual bytes
  return owned result, request identity and reservation, including on failure

owner
  validate the immutable raster once, then check view and device generations per subscriber
  detach stale subscribers, cancel only after the last leaves, release each lease exactly once
  on success retain image identity, upload, paint current overlays and publish trace
  retire CPU and GPU claims only at their actual last use
```

**M04 executor work.** M04 states how each item is resolved under D09. The detail below is the reasoning. The call above is a correctness control. The pilot has four separate engineering obligations. Keep the shipping workspace unchanged for M02. From M04 onward record any experimental core changes as distinct patches and rerun the unmodified control.

1. **Cancellation.** [file_request.rs L181-L191](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/native/pdf-page-ops/src/file_request.rs#L181-L191) exposes no cancellation parameter. [file_request.rs L330-L369](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/native/pdf-page-ops/src/file_request.rs#L330-L369) contains no between-strip cancellation check. Discarding a result prevents stale display but does not free a busy decoder. Drop queued work immediately. Time cancel to next useful frame and to release of the sole decode slot separately. For E, terminate an overdue read-only child, wait for confirmed death, retire the epoch and reopen from a valid lease. Keep durable jobs outside that process. For D, budget cooperative checks through preparation and decode, including the longest uninterruptible call. No unsafe thread termination. Eliminate D if it cannot serve the next request within the agreed interaction limit.
2. **Cache lifetime.** [file_request.rs L68-L97](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/native/pdf-page-ops/src/file_request.rs#L68-L97) defaults `tile_source()` to absent. Supply a revision-fenced identity or expect no reuse. [file_request.rs L301-L324](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/native/pdf-page-ops/src/file_request.rs#L301-L324) takes the previous entry and discards it on a different or ineligible key. A failure before this point need not clear anything. Successful eligible renders put a page back. Idle threads lack an explicit clear operation. Retire workers or add a worker-local release operation with acknowledgement on close, pressure and revision invalidation. Check allocator residency separately from object destruction.
3. **Large edits.** The key requires a nonempty revision and combined byte lengths of revision, source path and raw slice options ≤65,536. [renderPdfPageTiles.ts L105-L142](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/app/modules/pdf-viewer/engine/pdf-document-source/renderPdfPageTiles.ts#L105-L142) captures live edits and forwards them per region. [pdfPageImage.ts L16-L35](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/packages/contracts/pdfPageImage.ts#L16-L35) permits 256 appearance documents with up to 45 × 1024² aggregate encoded characters. Test the real payload. A proposed alternative interns immutable, validated appearance data per session with a content digest and exact identity check. Include all slice semantics, bind to a revision and evict on release. A new outer tile key alone cannot change the executor. Test invalidation on undo, replacement, reorder and identical-length changed content.
4. **Copies.** The runner parses a JSON payload, materializes strip pixels with overlap where applicable, then passes a borrowed slice to a sink. Count the simultaneously live strip, destination, optional conversion, staging and GPU buffers. Measure an owned single-strip return or direct bounded destination as a separate core change, with the existing sink as oracle. Keep the general positional API for operations requiring readback. Claim zero copies only at a boundary proven by allocation and lifetime traces.

For the first sink test, intentionally issue out-of-bounds writes, odd offsets, short reads, gapped or truncated output, cancelled work followed by valid work, and two successive requests reusing the prepared-page cache. Verify that the worker cannot read an uncommitted append or publish another request's bytes. For an in-memory path, use checked source lengths and offsets even on ARM64. Treat opaque buffers, straight alpha and compressed streams as different outputs. No decoder should infer packing from length.

**Length oracle.** The direct [file_request.rs L1164-L1169](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/native/pdf-page-ops/src/file_request.rs#L1164-L1169) result has page count and data. Only the [page.rs L89-L108](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/native/evb-engine/src/page.rs#L89-L108) wrapper supplies the flushed stage position as bytes. In D track accepted write intervals, check exact raw coverage or packed-stream exhaustion at the required pixel count, and compare the decoded image with the independent control. In E also verify the descriptor against the received buffer. Comparing two fields copied from the same counter proves nothing about holes.

### 3.6 Concrete race traces for the pilot

| Ordered actions | Single expected terminal observation | Why a naive implementation fails |
|---|---|---|
| Open A → request tile 3 → close A → open B at same path → old tile arrives | B's pixels only, old lease released, no navigation to A | A path and page index can stay the same after replacement. |
| Zoom 100 → 210 → 100 before the middle draw completes | Correct final anchor and scale, no late jump, no duplicated image reservation | The final numeric scale matches the original but edit state or device may differ. |
| View A and B linked → change note in A → Save in B → edit again in A before acknowledgement | Both show latest live state, disk contains exactly the frozen save, newer edit stays dirty | A single dirty boolean loses the later edit. |
| Start page reorder → delayed search hit → switch windows → undo | Search hit resolves only against a valid mapping, no activation of an unrelated tab | UI focus cannot be used as the destination of an asynchronous effect. |
| Stage export → user cancels immediately before replace or immediately after | Before commit leaves the old destination. After commit reports the true outcome and cleanup state. | A cancellation flag cannot reverse a file replacement. |
| Move tab → source closes during destination restore → crash → reopen | One recoverable copy with correct owner, images and drafts, no double replay | Topology and storage may commit at different times. |
| A and B share one raster → A closes → result arrives | B alone receives the result. If B also moves away, cancel once and retire the reservation. | The initiating window cannot speak for every subscriber. |
| Shared-slot writer times out → new request → late completion | Keep old storage charged and unavailable until release or confirmed writer death and final reader release. Use a separate budgeted buffer or wait. Reject late messages by epoch. | A generation check cannot prevent an outstanding writer from changing reused bytes. |
| Begin update → active note fails to checkpoint → choose Cancel | Existing app remains usable, update is not applied and no failure attempt is charged | A timer may outlive a cancelled shutdown. |

## 4. Dependency, build and platform feasibility

### 4.1 Reproduce a buildable graph

| Item | Baseline or control | Required proof |
|---|---|---|
| Rust | [rust-toolchain.toml](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/rust-toolchain.toml), [rust-toolchain.toml](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/native/rust-toolchain.toml), [Cargo.toml](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/native/Cargo.toml) pin the existing toolchain family. GPUI selection uses `cfg_select!`. | A minimal macro check failed with E0658 on 1.92.0 and compiled to metadata on 1.99.1 on macOS. This does not identify a complete compatible toolchain. Start with 1.100.0, pinned by both the [release source](https://github.com/zed-industries/gpui/blob/531fd5df2f7fb9c6f8406f885c5254dfa5755ba9/rust-toolchain.toml) and the reviewed main revision, test the complete combined graph, then decide whether to upgrade shared builds. |
| GPUI | [Published v0.3.0 source](https://github.com/zed-industries/gpui/tree/531fd5df2f7fb9c6f8406f885c5254dfa5755ba9) versus [reviewed main](https://github.com/zed-industries/gpui/tree/0ca31732c30d6992615bc084acc6fcb2a7b36e8c) | Pin registry package checksums and lock or use a coordinated Git revision for the whole family. Record all platform, renderer and feature selections. Never mix a Git core with a registry platform unknowingly. |
| Companion reader | [evb-pdf-rs c16c25359625](https://github.com/evb0110/evb-pdf-rs/tree/c16c253596251b1d65ea27da9a38a6744c0cbcde) and [Cargo.toml](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/native/evb-engine/Cargo.toml) | Compare exact source identities, patches, features and codec versions with production. Preserve custom interpreter behaviour, profiles and optimizations. |
| Cargo root | [Cargo.toml](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/native/Cargo.toml) and [Cargo.lock](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/native/Cargo.lock) | Patches are resolved at the consuming root. Inspect djvu-iw44, djvu-jb2, zune-jpeg, hayro-jpeg2000 and transitive codec resolution. A nested workspace does not inherit another root's patches by wish. |
| Binding | [lib.rs L116](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/native/pdf-page-ops/src/lib.rs#L116), [protocol.rs](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/native/evb-engine/src/protocol.rs) | A Rust file operation has typed fields and a byte payload. The engine job API still uses serialized requests. Do not invent a new copy of each enum or assume all arguments are already type-safe. |
| Assets | [nativeResourceManifest.ts](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/scripts/nativeResourceManifest.ts), [generateElectronBuilderResources.ts](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/scripts/generateElectronBuilderResources.ts) | Include OCR models, fonts, icons, print tools, locale data, shader requirements and notices. Rebuild with networking unavailable at run time. Audit license and redistributability of each asset separately. |

The upstream [toolchain](https://github.com/zed-industries/gpui/blob/0ca31732c30d6992615bc084acc6fcb2a7b36e8c/rust-toolchain.toml) and the actual [platform selector](https://github.com/zed-industries/gpui/blob/531fd5df2f7fb9c6f8406f885c5254dfa5755ba9/crates/gpui_platform/src/gpui_platform.rs#L63) are better evidence than package version text. R03 found an Arc to Rc atlas ownership change and RGBA to BGRA readback change between tag and main. Keep framework values on the correct thread and verify byte order using actual package sources, including prebuilt shader identity. Pin exact hashes in the trial record. Do not apply a desktop toolchain bump to WASM, Android, model baselines and production CI in the same change as the UI experiment.

**Build review packet.** For each release target collect host OS and SDK, compiler and linker versions, Cargo metadata with resolved features, duplicate dependency tree, lockfile diff, build profile, symbols before stripping, stripped and signed sizes, runtime dependency list, shader compilation logs, license inventory and launch smoke from a clean user account. A successful target query or `cargo check` neither links the platform SDK nor opens a window. Require a release link, cold launch and real input before marking the row passed. Compare clean and incremental build cost for maintainability as well.

### 4.2 Platform matrix

| Lane | Required coverage | Specific go or stop question |
|---|---|---|
| Windows 10 x64 | Existing lower supported builds, representative 22H2, older integrated graphics, 2 and 4 GiB pressure, rotating storage, display scaling | Can the app open an ordinary document, draw correct glyphs, recover a device loss and close safely without user intervention? Record actual OS build and driver. |
| Windows 11 x64 | 4 GiB baseline and ordinary 8–16 GiB, integrated and discrete display, mixed DPI, RDP | Does focus, input latency, window transfer and print remain correct after DPI or session change? Use supported hardware for acceptance. |
| Windows ARM64 | Native ARM64 build on real hardware with touchpad and normal display driver | Are helpers, print, process lifetime, file association and updater native and architecture-correct? An x64 build under emulation does not answer this. |
| Store | Isolated installed AppX per supported architecture, clean and upgrade | Is identity preserved, old data accessible and self-update disabled? |
| macOS | Apple Silicon on 14 and current supported release, standard and Retina scale, external display | Does Metal, text fallback, AppKit input, VoiceOver, system menu, Print, Open With and signed update work? |
| Linux | Ubuntu 22.04 or equivalent glibc 2.35 and newer supported environment, x64 and ARM64, X11 and Wayland | Do graphics, portal or native dialogs, fonts, IME, AT-SPI and print work on packaged deb without new undeclared dependencies? |

**Pilot coverage.** M02 builds the same revision and dependency set for every supported architecture. M03–M09 exercise the common workflow on macOS and Linux, and on Windows 11 and Windows 10 within the scope and batched runs of D25. Use the same PDF, DjVu, edit and recovery fixtures. Record actual backend, input method, scaling, accessibility and output per system. Platform-specific mechanisms may differ. The user must reach the same result. Run X11 and Wayland where behaviour depends on the display server. Extend the checks to the full release matrix in M24–M27, including native ARM64 hardware, supported OS floors and each distribution channel.

**Available Windows environments on BGK.** Host configuration checked 19 December 2026. Use `bgk-win11` (Windows 11 Pro x64, 4 vCPUs, 8 GiB) for development, native builds and repeatable functional checks. Use `bgk-win10` (clean Windows 10 22H2 x64, 2 vCPUs, 6 GiB) for packaged launch, missing-runtime detection, file handling and non-ASCII profile paths. Bring a self-contained package to the clean guest. Keep development tools on the development host. Both guests have virtual VGA. Record the actual selected rendering backend at runtime. Keep physical HDD, low-RAM, integrated-GPU and Windows ARM64 claims separate. The VM inventory verifies capacity only. No viewer ran as part of this check.

**Windows evidence.** [GPUI DirectX creation](https://github.com/zed-industries/gpui/blob/531fd5df2f7fb9c6f8406f885c5254dfa5755ba9/crates/gpui_renderer_d3d11/src/directx_devices.rs#L92-L194) enumerates adapters, requests 11.1, 11.0 or 10.1 feature levels, and checks structured-buffer support. It obtains [IDXGIFactory6](https://learn.microsoft.com/en-us/windows/win32/api/dxgi1_6/nn-dxgi1_6-idxgifactory6), documented from Windows 10 version 1803. That floor alone is not a complete API audit. Inspect imports of the executable, loaded libraries and delay-loaded symbols against the declared supported builds. A lower floor conflict triggers an explicit compatibility decision or a tested alternate path.

Microsoft documents [WARP and adapter enumeration](https://learn.microsoft.com/en-us/windows/win32/direct3darticles/directx-warp). Availability does not guarantee that every GPUI initialization and present failure falls back automatically. Record selected adapter, vendor/device ID, feature level, hardware/software status, reason for fallback, whether an actual frame appeared and idle CPU. Exercise driver-disabled, RDP reconnect, monitor change, suspend and device reset separately. Do not disable a real user's adapter. Use a controlled VM or dedicated test system. A VM is useful for failure paths and cannot replace a physical rotating disk or old integrated GPU measurement.

If acceleration fails, try a verified automatic fallback once, invalidate device-specific handles, retain the session and reopen the last valid frame from bounded CPU state. If the result cannot render, expose a native diagnostic with a recovery option, preserve drafts and stop crash loops. A dialog alone fails the supported-reader gate. Investigate one bounded alternative, e.g. a Windows software compositor using compatible OS APIs or an alternate toolkit with a tested software renderer. Avoid requiring environment variables or a driver tutorial. Current Electron [GPU recovery policy](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/electron/processDeathRecovery.ts) provides reference behaviour. Chromium flags have no effect on a native host.

**Linux graphics at M03.** The pinned [wgpu configuration](https://github.com/zed-industries/gpui/blob/531fd5df2f7fb9c6f8406f885c5254dfa5755ba9/crates/gpui_renderer_wgpu/Cargo.toml#L47-L50) includes GLES and Vulkan support. The [native instance](https://github.com/zed-industries/gpui/blob/531fd5df2f7fb9c6f8406f885c5254dfa5755ba9/crates/gpui_renderer_wgpu/src/wgpu_context.rs#L491-L514) requests Vulkan and GL. Neither a Vulkan-only floor nor a guaranteed fallback follows. On Ubuntu 22.04 X11 and Wayland, log actual compiled features, loader and Mesa versions, adapter enumeration, rejected features, selected backend and surface configuration. Exercise old integrated graphics, a VM without accelerated graphics, Mesa lavapipe (Vulkan) and llvmpipe (GL), then a missing or unusable Vulkan path. Backend forcing is diagnostic only. Repeat default launch without overrides. Verify real text, image upload, resize, present, idle CPU, latency, memory and recovery. A supported configuration without a usable default route blocks that lane.

**macOS graphics at M03.** Open the same reader on Apple Silicon with Metal. Verify first paint and subsequent frames after resize, backing-scale changes and sleep or wake. Check AppKit focus, menu actions, a composed edit and VoiceOver access to the field. Repeat document-level checks with real pages as M05–M08 land.

**Known constraints at the released GPUI pin.** These source findings direct tests. They do not predict failure rates.

| Stage | Source evidence | Smallest useful check |
|---|---|---|
| M03 Windows | [GPUI platform.rs L405-L430](https://github.com/zed-industries/gpui/blob/531fd5df2f7fb9c6f8406f885c5254dfa5755ba9/crates/gpui_platform_windows/src/platform.rs#L405-L430) can panic before the launch callback. [GPUI platform.rs L466-L487](https://github.com/zed-industries/gpui/blob/531fd5df2f7fb9c6f8406f885c5254dfa5755ba9/crates/gpui_platform_windows/src/platform.rs#L466-L487) can panic on the presentation thread after retries fail. | Distinguish failed initial attachment, successful reset and exhausted recovery. Confirm new presented frames after recovery or an independent usable fallback. A live PID alone fails. Preserve drafts. |
| M07 Windows | [GPUI directx_renderer.rs L1376-L1383](https://github.com/zed-industries/gpui/blob/531fd5df2f7fb9c6f8406f885c5254dfa5755ba9/crates/gpui_renderer_d3d11/src/directx_renderer.rs#L1376-L1383) lacks the normal teardown cleanup exercised in [GPUI headless.rs L370-L403](https://github.com/zed-industries/gpui/blob/0ca31732c30d6992615bc084acc6fcb2a7b36e8c/crates/gpui_renderer_d3d11/src/headless.rs#L370-L403) at a later revision. | Close a second test window while the first stays idle. Compare retained target references before and after another draw. Do this with a minimal window pair, before building tab transfer. |
| M22 Linux | [GPUI client.rs L1849-L1881](https://github.com/zed-industries/gpui/blob/531fd5df2f7fb9c6f8406f885c5254dfa5755ba9/crates/gpui_platform_linux/src/linux/x11/client.rs#L1849-L1881) exports text and [GPUI clipboard.rs L173-L181](https://github.com/zed-industries/gpui/blob/531fd5df2f7fb9c6f8406f885c5254dfa5755ba9/crates/gpui_platform_linux/src/linux/wayland/clipboard.rs#L173-L181) sends text. A same-process read can mask missing PNG output. | Paste a known region into another image application on X11 and Wayland. Check pixels and dimensions. Evaluate the [GPUI clipboard.rs L188-L211](https://github.com/zed-industries/gpui/blob/0ca31732c30d6992615bc084acc6fcb2a7b36e8c/crates/gpui_platform_linux/src/linux/wayland/clipboard.rs#L188-L211) fix or a narrow adapter only where needed. |
| M24 macOS | [GPUI platform.rs L427-L441](https://github.com/zed-industries/gpui/blob/531fd5df2f7fb9c6f8406f885c5254dfa5755ba9/crates/gpui_platform_macos/src/platform.rs#L427-L441) appends cloned actions during menu builds. [GPUI platform.rs L1718-L1739](https://github.com/zed-industries/gpui/blob/0ca31732c30d6992615bc084acc6fcb2a7b36e8c/crates/gpui_platform_macos/src/platform.rs#L1718-L1739) tests later replacement behaviour. | Rebuild menus after locale and Recents changes. Check bounded live actions and functioning Dock commands. Avoid rebuilding an unchanged menu. |

Use the same locked GPUI family for each comparison. A later upstream fix is a candidate to verify, never evidence the selected binary contains it.

**Desktop differences.** Check [GPUI's platform configuration](https://github.com/zed-industries/gpui/blob/531fd5df2f7fb9c6f8406f885c5254dfa5755ba9/crates/gpui_platform/Cargo.toml). Exercise font-kit on macOS and both X11 and Wayland builds. Ship documented runtime prerequisites, never a developer machine assumption. Verify fallbacks when a portal is missing or denied, display server unavailable, installed fonts incomplete or selected locale has longer strings.

## 5. Rendering, memory and responsiveness

### 5.1 One coordinate system per purpose

A proposed page record stores original document coordinates, effective crop and rotation, transformed bounds, scroll-row identity and the forward/inverse transform between PDF points or DjVu image coordinates, layout units and device pixels. Pass the same transformation to every layer. Derive tile clips by outward rounding at final device scale. Derive selection endpoints from source geometry and visual clusters before raster rounding. Store edits in document coordinates. Put all margins, gutters and toolbar insets in the same layout projection used for hit testing.

- Preserve nonzero or negative page origins, CropBox versus MediaBox, page rotation versus view-only rotation, non-square pixels where supported, mixed page sizes and vertical writing. Reject singular or nonfinite transforms without poisoning later pages.
- Capture the page point under the pointer before zoom, sidebar toggle, rotation, menu scale or monitor change. Restore that point after layout, clamp to valid extents and handle pages that disappeared. Anchor by page identity and local coordinates. For a resized spread choose the page that contained the point.
- Implement single, continuous and facing variants, including cover offsets and last unpaired pages. Compare row ties, page-number changes, navigation history, programmatic jump refinement, keyboard paging and scroll reversal with [pdfViewportGeometry.ts](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/app/modules/document-viewer/layout/pdfViewportGeometry.ts) and [getViewportVisibilityFromDom.ts](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/app/modules/pdf-viewer/engine/pdf-scroll-visibility/getViewportVisibilityFromDom.ts).
- Protect the user's later scroll or page change from a delayed initial position or auto-fit result. Compare first and final location on the same input. A late shift is a failure even when the final still is correct.
- For very long documents, use page-local transforms and a bounded viewport origin. Test deep jumps and 125/150/175% display scale for precision loss independently of smooth scrolling.
- Reproduce R01 controls. With two 100×100 pages at x=0 and 120, current page 2, window width 500, vertical interval [50,70), the observed partial tie picked 1. Interval [0,100) retained 2 and [150,160) yielded no visible page. Recheck against BASE after the latest navigation fixes. A difference demands a named behaviour decision.

### 5.2 The first native PDF implementation

1. Open a revision-pinned positional source under a read lease. Fetch page count, opening geometry and first visible range before whole-document metadata. Do not preload a multi-gigabyte file or synchronously hash every byte on the UI thread. Respect the existing witness process for operations that require a complete identity.
2. Issue the same operation, page numbering, slice intent, appearance edits, transparency, optional content, page box and revision as the reference. Prefer [file_request.rs L53-L97](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/native/pdf-page-ops/src/file_request.rs#L53-L97). Its cloneable interface supplies source lengths, positional reads, writes and readback of the destination. Preserve that readback for operations that need it. Choose a bounded memory sink only for admitted viewport results.
3. Validate dimensions, row pitch, matrix, offset, source count, overlap and checked byte arithmetic before admission. Current transfer limits include 32,768 on a side and 16,777,216 pixels per request. Choose normal low-memory tile sizes far below those ceilings. Respect any smaller backend or engine limit and its inner strip policy. A full 16,777,216-pixel RGBA destination alone is 64 MiB.
4. Prefer uncompressed output for same-process use. For isolated transport, compare bounded plain bytes with existing packed runs for identical requests. Reuse existing operation errors and preserve the revision check on completion.
5. Track what is retained by each worker. The prepared-page cache is thread-local. Round-robin routing of the same page can multiply parsed state and decode work. Prefer worker affinity within a document revision, a small queue and an explicit retirement policy. Do not let affinity starve the newly active window.
6. Choose native raster tiling for M05–M07. Budget no GPUI display-list interpreter in the pilot. A and B retain automatic Canvas routing. [paintPdfDisplayList.ts L94-L133](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/app/modules/pdf-viewer/runtime/rendering/paintPdfDisplayList.ts#L94-L133) uses a blend layer and [createPdfPagePainter.ts L103-L150](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/app/modules/pdf-viewer/runtime/rendering/createPdfPagePainter.ts#L103-L150) caches list state. Run P04 first with ordinary routing, then force the same raster requests in a separate Electron control. Record list acceptance, rejection reason, bitmap reuse, glyphs, dashed strokes, stencil masks, group blending, thin edges, zoom to final detail, CPU/GPU time, energy where available and bytes uploaded. Add a known list-eligible fixture if P04 never takes that path. The second comparison explains costs and cannot replace the first. If raster fails quality or sustained zoom goals, stop that design at M10. A replay alternative needs a named renderer, exact command coverage, fallback semantics, size and independent images before M15. No assumption of Canvas-equivalent GPUI primitives.
7. Apply layers in a documented order, with one authoritative source for each appearance. Compare base content, native appearances, suppressed live originals, edited shapes, selection/search overlays, controls and handles. A note may otherwise paint twice, disappear after zoom or be missing from print.
8. Paint an opening placeholder only as a clearly separate loading state. A low-resolution approximation must belong to the correct page, revision, crop and orientation. Keep the prior sharp image during a compatible transform until replacement is ready and budgeted. Never use old document content to hide a blank new page. Accessible state must agree with what the user can act on.

### 5.3 Tile identity, residency and GPU lifetime

Proposed key for an immutable raster includes document and durable revision, live appearance digest, page identity, effective slice options, layer visibility, background, crop and orientation, exact device transform or a proven equivalent quantization, scale, rectangle with gutter and colour policy. A window and device generation key a GPU representation separately. Never key by page number or filename alone. Retain the image handle across paints of the same bytes. A fresh render image each frame defeats the atlas cache.

```text
unrequested → reserved → decoding → CPU ready → upload pending → visible
                    ↘ stale / failed / cancelled → retire
visible → retained only under reserve → reused or retired
retire → wait for outstanding renderer references → release bytes and lease
```

- Charge estimated decode scratch, output buffers, conversion copies, queued uploads and retained GPU allocations before starting work. Reconcile against actual sizes at each transition. A zero-sized or stale draw still releases its lease. A cache eviction request alone does not prove the renderer freed the texture.
- The [D3D11 atlas](https://github.com/zed-industries/gpui/blob/531fd5df2f7fb9c6f8406f885c5254dfa5755ba9/crates/gpui_renderer_d3d11/src/directx_atlas.rs#L19-L34) uses a default 1024² atlas and gives a texture its own allocation when either dimension exceeds 512. [wgpu](https://github.com/zed-industries/gpui/blob/531fd5df2f7fb9c6f8406f885c5254dfa5755ba9/crates/gpui_renderer_wgpu/src/wgpu_atlas.rs#L18-L32) has a similar rule. Test **uploaded dimensions** of 512, 513 and 516. Include 256, 508, 512 and 1024 core sizes with 0 and 2 device-pixel borders. A 508 core plus four can fit the threshold. A 512 core plus four cannot. Treat packing, bleed, draw counts and fragmentation as measured variables. A CPU gutter cropped before upload does not enlarge the GPU texture.
- [GPUI 0.3.0 window cache](https://github.com/zed-industries/gpui/blob/531fd5df2f7fb9c6f8406f885c5254dfa5755ba9/crates/gpui/src/window.rs#L1228) has a 64 MiB inactive image limit per window. It is neither prepaid memory nor a whole-app bound. The setter in that version is test-only. Request removal through the public image lifecycle, observe retirement and reaping, and justify a minimal upstream change only if the shipping API cannot enforce a required limit.
- The rasterizer returns ordinary CPU RGBA. Inspect the exact GPUI image constructor and backend format at the pinned version. Validate red/blue, straight versus premultiplied alpha, row origin, stride, transparent edges over black and white, and scaled sampling. Keep a deliberately swapped channel control. R04's Mesa upload corrected the channel order. It did not test a Windows compositor. Do not introduce an unconditional swap based solely on a main-branch API.
- Compare the four right-angle rotations, fractional zoom and subpixel pan against whole-page renders. R04 found a one-pixel difference on one stitched rotation and several single-channel differences between native and WASM on a synthetic curve. Require exact bytes for lossless transport of identical input bytes. For independent paints, examine structured differences, thin strokes, faded ink and seams, with an explicit reference and tolerances decided before scoring. A high global similarity can hide a clipped Syriac point.
- Discard all GPU handles from a lost device. Keep only safe CPU data that fits the pressure budget. Repaint current content in order of user attention and cancel retired generations. Test loss between upload and present and while a modal dialog is open.

### 5.4 DjVu needs its own budget

Use the current range-based index and authorized component resolution. Never assume an indirect index is the entire document. Open only permitted siblings under the correct grant. Check missing components, duplicates, case changes, Unicode, reordered ranges and denial outside the allowed set. Preserve dimensions, DPI, mode, text zones, outline, opening page and target mapping. See [djvu_read.rs](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/native/evb-engine/src/djvu_read.rs) and [render.rs L467-L583](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/native/evb-djvu/src/render.rs#L467-L583).

**Required M06 interface.** BASE [djvu_read.rs L783-L790](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/native/evb-engine/src/djvu_read.rs#L783-L790) opens the document per request. [djvu_read.rs L913-L952](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/native/evb-engine/src/djvu_read.rs#L913-L952) renders with `rect: None` and offers PNG, PPM, PGM or PBM. [render.rs L467-L492](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/native/evb-djvu/src/render.rs#L467-L492) accepts a validated rectangle lower down. Keep the existing job as a full-page oracle. Add a stateful viewer worker over the decoder with the following protocol.

| Message | State and result | Negative control |
|---|---|---|
| Open | Bind session, epoch, revision and authorized component map. Return count, geometry and initial metadata. | Missing, duplicated or replaced component, denied sibling, stale revision |
| Render | Supply one-based page, mode, target size, orientation, rectangle, request generation and byte allowance. Return bounded pixels with explicit format, origin and stride. Charge RGB or mask conversion to RGBA. | Invalid bounds, overflow, oversized scratch, wrong orientation, stale slot |
| Release or cancel | Drop queued work, reclaim inactive pages and acknowledge the last use of each borrowed buffer. Retire a stuck worker by epoch. | Same page requested four times, rapid tab switch, revoke grant during component read |
| Close or crash | Drop session and component leases. Reopen with a fresh epoch only from valid inputs. | Late result, changed component and concurrent conversion in a separate job |

A persistent document can still decode the same source repeatedly. Count opens, component reads, full decodes and retained bytes separately. Require one shared decode or one admitted screen conversion for concurrent requests that would otherwise duplicate a full decode. Compare composed rectangles against the full reference before accepting a cache.

R04 reports matching samples in five rectangle trials including pages 1, 17 and 80 of Eusebius. Some downsample routes are specialized. The general path can decode native RGB, resample and then extract the rectangle. A 2956×4328 RGB image costs 38,380,704 bytes before conversion. Compute allocation from actual dimensions at admission. Four independent small requests must not start four full decodes of the same page. Compare one retained decoded page, shared subsampling, and a single screen-sized conversion. Treat masks, photo-art, layered colour, 72/300 DPI mixtures and enormous malformed pages separately.

Scheduling acceptance requires that the visible page starts before remote thumbnails or far-away pages, page count survives display-mode changes, and switching to another tab does not terminate an admitted conversion. Test OCR-free text zones separately from pixel appearance. The Eusebius pages probed by R06 had no text. Use the separate searchable fixture to prove text functionality.

### 5.5 Pressure, disk and idle policy

Baseline [hostResourceProfile.ts L44-L64](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/packages/contracts/hostResourceProfile.ts#L44-L64), [workspaceMemoryBudget.ts](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/app/modules/document-viewer/runtime/workspaceMemoryBudget.ts) and [workspaceMemoryBudget.test.ts L40-L74](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/unit/app/modules/workspace-shell/memory/workspaceMemoryBudget.test.ts#L40-L74). The numeric pool and reserve columns describe BASE. Native trials use separate limits below. A limit is not a measured allocation.

| Host | Raster pool reference | Free reserve reference | Healthy warm views | Proposed first behaviour |
|---|---:|---:|---:|---|
| ≤2 GiB | 128 MiB | 384 MiB | 0 | One active page decode at a time initially. No inactive full-resolution tabs. Demand-first thumbnails. |
| >2 through 4 GiB | 192 MiB | 512 MiB | 1 | Permit measured forward read-ahead. Drop warm view under pressure. |
| >4 through 8 GiB | Use current host function, including clamps | 768 MiB compact reserve | Read current profile | Permit a second concurrent request when it shortens measured navigation. |
| Larger or unknown | Reproduce BASE host computation and defaults | Host policy | Host policy | Unknown memory is its own trial. Avoid treating it as unlimited. |

**Native 2 GiB experiment.** Compare 32 and 48 MiB caps for retained CPU raster data across all windows with no speculative inactive views. Account separately for decoder scratch, upload staging, live graphics allocations, font caches and child processes. An ordinary page that needs more than the admitted space must use smaller working regions or shed old generations. A GPUI cache ceiling does not establish actual residency. Measure retirement after explicit image release, after window teardown and after worker exit.

Use a provisional settled private working-set worksheet for G03. For example, 70 MiB for shell and controls, 30 for incremental worker overhead, 32 for CPU tiles, 40 for retained decoder state and 28 for other private allocations exhaust 200 MiB. These are mutually exclusive planning allowances, with no evidence that any component fits yet. At 48 MiB for tiles, recover at least 16 elsewhere or report the overage. Count a buffer once in the process-tree total. Report shared and device allocations alongside it. The 38,380,704-byte DjVu example is about 36.6 MiB before conversion. Distinguish that busy sample from settled reading after the cache and worker timers. Trace every high-water interval and test G09 under pressure even if G03 passes.

At M14 compare two then three registered windows on 2 GiB and three then four on 4 GiB. [hostResourceProfile.ts L359-L388](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/packages/contracts/hostResourceProfile.ts#L359-L388) floors each share at 64 MiB. Summed BASE allowances go from 128 to 192 MiB and 192 to 256 MiB respectively. Close one window and compare reallocation, actual usage and visible detail. Keep this separate from four tabs in one window.

Adopt a process-wide reservation ledger. Existing raster limits provide a starting point for comparable quality. They do not include every allocator, font, file cache, engine heap, GPU commitment or child. Report both logical reservations and observed system use. On a 2 GiB machine, 24 visible 512² RGBA tiles cost 24 MiB of image bytes, or 48 MiB if both CPU and GPU copies are distinct and fully resident. A second generation may double that. Add worker scratch and atlas slack before admitting speculation. Integrated graphics may share physical pages. Do not sum overlapping OS counters as if they were disjoint.

Under pressure, first cancel invisible speculative work and stop background thumbnails. Then evict inactive pages and old zoom levels, reduce concurrency, switch to small bounded detail regions and suspend optional job starts. Preserve current work throughout. Reserve the visible path before prefetch. For extreme pages, reduce resolution temporarily and explain any limit that prevents full detail. Preserve the engine's independent admission bounds. Use host hysteresis and log transitions without paths. Test contention with an OCR job and search index underway, then release pressure and verify recovery without oscillation.

Avoid touching the full catalog or loading models, updating provider manifests and initializing developer diagnostics on the critical path. Bound file-prefetch distances and count seek-heavy reads, temporary output, page faults, and bytes reread on reversal. Avoid continuous redraw on a static page. Time quiescence after closing a book and restoring a cold tab. Current warm-engine idle lifetime is approximately 30 seconds under its idle conditions. Record measurements on both sides of it.

## 6. Measurement protocol and product targets

**How this section binds.** D20 and W11 set the default: the M01 harness, five warm runs, raw values and medians. Section 6.1 names the workloads the stages cite. Section 6.2 is the full protocol, used only for a result within 10% of a gate or at the owner's request. Section 6.3 holds the frozen targets (D21). Checks that need hardware outside the fleet go to section 18 (AS4).

### 6.1 Workload matrix

| ID | Starting state and input | User action | Primary evidence |
|---|---|---|---|
| P01 | Clean profile, no document, offline | Launch via installed shortcut, open and dismiss menu | Responsive shell, system prompt count, cold faults, total helper tree, steady idle |
| P02 | Closed app, original Nöldeke file | Explorer double click, scroll forward then reverse, 100% to 210% to fit | First correct visible page, bytes moved by route, edge readiness, duplicate page requests |
| P03 | Reckendorf, dim type and noise | Read whole page then crop detail at high zoom | Legible strokes and background tone, pressure, view continuity |
| P04 | Typeset plus photograph, mixed vector work | 125% DPI then 150%, wheel zoom at glyph, slow horizontal pan | Glyph position, fringing, clipping, display list versus same-matrix raster, CPU and upload cost |
| P05 | Eusebius 80-page DjVu | Jump 1→17→80→1, rotate, switch spread, expand thumbnails | Correct page identity/count, component reads, mask detail, resident decoded bytes |
| P06 | Bundled, indirect and bookmarked DjVu controls in appendix C | Verify page-one text and empty page two, navigate the second component bookmark, remove one sibling on a copy. Test a later hit on the derived reversed book. | M06 validates zones, target mapping and refusals. M16 follows actual search results. |
| P07 | 1,000 and 2,500-page generated books plus a genuinely large file | Deep page jump, rare and absent search, common hit, next/previous, reverse | No whole-file eager copy, first result versus completion cost, cancellation, peak tree and index memory |
| P07E | PDF with unsaved pasted image, multiple pointed Syriac text boxes and dense ink in separate trials | Pan, zoom 100→210→100, undo, redo, replace one appearance, close and reopen a copy | Key bytes, miss reason, edit serialization and preparation cost, cache release, frame latency, identical appearance and saved result |
| P08 | Two linked windows and an unrelated book | Navigate independently, edit in one, move dirty tab, close source, save later change | Revision consistency, no lost work, retained texture cost by window |
| P09 | Mixed scripts, tagged and untagged OCR | Search pointed and unpointed text, copy, mark, rotate, undo, save, reopen, export DOCX | Original text, geometry, structured output, assistive traversal |
| P10 | Four-tab workload under pressure | Start OCR, scroll second book, resize third, dismiss fourth, cancel OCR, idle | Fairness, input delays, cleanup, keystroke loss, return to reserve |
| P11 | Recovery fixture with a focused draft and a pending publication | Interrupt before and after replacement, launch from file association | Correct destination, recoverable copies, no duplicate publication or startup loop |
| P12 | Physical printer or controlled queue, dirty PDF and selected pages | Preview, cancel, print and inspect output | Placement, range, cancellation, no implicit Save |
| P13 | Cold integrated GPU, software device and RDP | Resize across displays, suspend/resume, disconnect/reconnect | Successful present, adapter selection, stable input and no crash loop |
| P14 | Existing supported installation and populated profile | Upgrade, start, use all opt-ins separately, apply subsequent compatible update | Data and settings continuity, working associations, no unwanted service start |

P07E supplements P07 throughout the ledger. In M07 replay the same ordered edit snapshots, including undo and redo states. Treat user-facing edit creation and saved output as separate M08 and M17 checks. Record real serialized lengths without recording private text. Add controlled valid requests whose combined key sizes are 65,535, 65,536 and 65,537 bytes. Vary legal JSON whitespace in the raw slice for the exact boundary control and confirm the parser sees those sizes. Keep the physical source, page, revision and requested transform constant across repetitions of each case. Test empty revision separately. Compare A, selected B variants, E and D if implemented. Repeat with an abort between draws. At M05 and M07 inject an admitted edit snapshot if the editing UI is incomplete. M17 and M25 must repeat with actual editor input. For P07, M07 and M15 own deep navigation and load behaviour. M16 owns search UI, including next and previous across a bounded result window. For P09, M16 owns query, selection and copy, M17–M18 own markup and rotation with reopen, and M20 owns structured DOCX. Only the combined evidence closes the whole journey.

Keep the small historical fixtures and synthetic baselines. Add a permission-cleared long monograph with a real table of contents and OCR, one high-DPI colour spread, multi-gigabyte PDF, one image-only DjVu and one born-digital book with mixed scripts. Record hashes, page ranges, rotation, viewport size, zoom, monitor scale and source accessibility. Private corpus results may use opaque fixture IDs. Never publish the books, their paths or their extracted text in telemetry. Missing corpus coverage is **unrun** and cannot silently become a pass.

### 6.2 Full measurement protocol

1. Freeze reference and candidate flags, GPU backend and driver, hardware, disk, OS build, display refresh, power mode, DPI, locale, helper configuration and model versions. Use optimized, packaged builds with equivalent diagnostics. Verify unsigned development builds separately. Retain hashes and the exact revision plus any experiment patch.
2. Separate clean install, migrated first run, true OS-cold file launch, fresh-process warm-cache file launch, already-running open, interaction and post-close idle. Reboot a dedicated host for true cold runs. Mark uncontrolled caches honestly. Do not empty a user's OS caches. Record update scans and antivirus state instead of disabling protections to improve scores.
3. Screen warm-cache P01–P07 including P07E with five paired runs per selected contrast on the designated hosts for all three operating systems. Vary the dimension implicated by the trace. Use C for replay when diagnosing presentation costs. Freeze one safe integrated B and one live native finalist, D or E. Confirm critical warm differences on holdout data with 30 paired runs per selected contrast. Treat a run as one observation. Many frames within it do not increase the sample count.
4. Report every failure, sample denominator, p50, range, p95 for sufficiently sampled series, and paired ratios with uncertainty. For small cold samples show raw values and withhold tail estimates. Proposed confidence method is a paired bootstrap resampling runs within each host and thermal block. Publish the seed and intervals. If a result straddles a gate, classify it as unresolved and repeat. Do not pool x64 and ARM or average a regression away.
5. Start launch timing externally at the OS activation request. Record process creation, first shell present, first successful input acknowledgement, first correct visible content at target page, first final-quality present, selection readiness and complete background metadata separately. Include failure to open in the failure denominator and exclude it from successful timing samples.
6. Record real key, mouse, wheel or touchpad input to the first corresponding **presented** pixels via a synchronized OS present trace and independent capture or high-speed reference where possible. Distinguish engine done, upload done, frame submitted, composed and actually displayed. Record refresh rate, dropped or duplicate presents, longest gap, stale page and blank duration. GPUI callbacks, display-list completion and a 30 FPS recording cannot certify 120 Hz.
7. Use Windows ETW/WPR with process, disk, fault, GPU and presentation providers and inspect traces in WPA or a validated equivalent. Capture private committed bytes, private working set, hard faults, available memory, disk busy/queue and per-process GPU dedicated/shared counters. For macOS use Instruments and footprint with Metal and presentation traces. On Linux collect process-tree PSS and compositor evidence where available. Keep measures platform-specific and state unattributable driver memory.
8. Sample before launch, first content, busy peak, at end of input, 5 and 45 seconds idle, and after ten repeated open/jump/close cycles. Include UI, helpers, background workers and optional provider trees in the applicable run. Do not count shared mappings twice. Record both physical I/O and logical file bytes. Repeat with instrumentation off to estimate observer overhead.
9. Capture exact tiles for a deterministic reference replay and separately run the ordinary scheduler with production routing. Record actual counts of display lists, image decodes, tile calls, pressure evictions, peak in-flight bytes, stale cancellations, blocked time and upload bytes. Verify that a new renderer did not skip expensive features or silently choose lower quality.
10. Preserve the baseline diagnostics [assertPdfNavigationBlinkTraceSummary.ts](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/scripts/diagnostics/assertPdfNavigationBlinkTraceSummary.ts), [diagnosticFrameCapture.ts](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/scripts/diagnostics/diagnosticFrameCapture.ts) and [pdfTabPressure.ts](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/scripts/diagnostics/pdfTabPressure.ts) as regressions. R05 shows that passing an existing navigation lag threshold can still admit visible blank frames. Add a presentation-level observation for the new claim. Do not weaken the existing assertions.

**Additional Windows cold-start study.** Only after warm screening leaves a plausible decision-changing benefit, limit M07 cold confirmation to P01 and P02 on dedicated Windows benchmark machines. Pre-stage equivalent test profiles offline. For each workload run ten blocks, each containing A, the chosen B and the native finalist once, in pre-generated randomized order balanced across positions as closely as possible. Each observation gets a dedicated reboot and the same post-login readiness criterion. The planned sample costs 2 × 10 × 3 = 60 reboots per host, yielding ten within-block comparisons per pair per workload. Each observation is reused in two contrasts, so resample complete blocks. Spread the ten blocks across two days. Record invalid attempts and failures, preserve their denominators and distinguish any replacements. No hidden Cartesian expansion across tiles, pressure, workloads or repeat days. Estimate elapsed time from the first complete block. Additional blocks require a recorded reason and count. M25 repeats the fixed confirmation with the complete candidate and refreshed controls.

Freeze selection on independent warm results covering correctness, memory, response and containment. Resolve ties in favour of E. If either integrated control is missing, withhold a comparative native win. An A/B result stands independently. A stop decision needs no further runs. P01 measures the shell. P02 alone supplies the first-page time. For all three systems record an ordinary fresh-process launch and a warm reopen on matched hardware against that system’s Electron build. Reserve G04 for a real Windows 10 HDD machine. Do not infer physical storage timings from the BGK guests. System-cold performance on other hosts stays unmeasured unless separately scheduled.

**Trace contract for M01 and M07.** Give each run a unique ID and each input an ordered sequence. Use monotonic timestamps with explicit clock-domain calibration across processes. A minimal record includes run, variant, input sequence, document alias, revision alias, view generation, page, sampled rectangle, route, queue time, preparation time, raster time, stage bytes, upload bytes, present correlation ID, final status, release event and failure category. Record actual OS display events separately. A missing timestamp stays missing. Never fill it with a nearby callback. Keep a control with one known delayed and one deliberately stale frame to demonstrate the detector works.

The existing navigation assertion declares 750 ms for toolbar/body lag, 250 ms for blank runs, 120 ms for an intermediate visual and 2 pixels for target feedback geometry. Preserve the exact conditions in its implementation. A passing trace can still include a blank lasting several display intervals. The candidate trial must report each relevant event and consecutive blank duration, including the first frame in both directions. A low-detail but correct page is recorded separately from an empty shell, a deliberately blank PDF page and stale pixels.

### 6.3 Targets and decision rules

These targets are frozen (D21). They are neither promises to users nor results. Changing one needs the owner. Absolute limits protect the intended user. Relative results tell us if the replacement paid for itself.

| ID | Target under consideration | Denominator and interpretation |
|---|---|---|
| G01 | ≤50 MB Windows x64 direct download | Decimal complete installer with retained offline OCR defaults. Count optional downloads separately and show feature-complete total. Treat 40–55 MB as an earlier estimate only. |
| G02 | ≤80 MiB Windows blank idle private working set | Whole desktop process tree after 45 seconds, normal default profile, no opted-in integration. Also report private commit and immediate peak. |
| G03 | ≤200 MiB settled ordinary reading on the constrained Windows PC | One fit-width scan after 45 seconds, normal quality. Report combined peak, GPU use, hard faults, system free and active Word coexistence separately. A working set trimmed by paging fails the experience check. |
| G04 | ≤3 s median OS-cold to useful first page | P02, the original Nöldeke fixture on a real Windows 10 HDD machine. Separate responsive shell and warm-open timings. Deep remote or protected documents have separate cases. |
| G05 | 60 Hz interactive goal on fixed 60 Hz hardware | During continuously commanded resident scroll, ≥95% of scheduled refresh opportunities show correct, newly advanced content. Report longest hold and input latency. Count missed opportunities and repeated content. Exclude declared stationary periods. Score VRR separately. |
| G06 | Usable slower fallback | No manual flags, no input loss or unbounded stalls. Propose p95 input feedback ≤100 ms and ≥30 distinct frames/s during resident scroll on the nominated fallback. Measure and review separately. |
| G07 | 120 Hz exploratory | Only on a verified 120 Hz setup, report the 8.33 ms cadence, comparable quality and input latency. Never require this to accept an old office PC. |
| G08 | No user-visible loss | Exact text and meaningful structure, no unintended changes to saved bytes, no wrong-page frame, no unresolved broken appearance, no repeatable thin-ink loss. Publish all image differences with context. |
| G09 | No pressure collapse | No unexplained process death, runaway queue or steady growth through repeated cycles. If post-quiescent memory grows by >10% between cycles 3 and 10, investigate and rerun with longer series. Do not hide allocations by dropping live data. |
| G10 | Earlier hypotheses, evaluated independently | Report cold time ratio ≤0.5, idle ratio ≤0.5, large-document peak ratio ≤0.7 as separate hypotheses. Missing a stretch ratio does not itself invalidate a better absolute user experience. |

**M10 and M25 analysis.** The binding M10 lines are in section 14.1. The paragraphs from here to the accounting table are the fuller analysis for M25 and for a contested result. First require the same reader workflow on Windows, macOS and Linux. Each must pass G08 and G09 on the pilot workload, M03 input and graphics, M05–M06 reading, M08 editing and reopen, and M09 print and package checks. Review the local Electron comparison, package cost and return plan on each OS. Missing platform evidence leaves the decision open. A gain on one platform cannot offset a failure on another.

For each OS compare download size, launch to correct page, reading memory, interaction latency and output fidelity against that OS’s baseline. Use the same feature boundary for A, B and the finalist. Measure private working set on Windows, footprint on macOS and process-tree PSS on Linux. Investigate any repeated regression above 10%, missed applicable target or missing cost bound before expanding. Keep absolute counters and uncertainties separate by host. At M25 repeat with feature-complete packages.

**Additional evidence for the largest audience.** On the designated Windows benchmark hosts, retain the proposed 25% improvement threshold on two of the three metrics below, including conservative estimates for missing features and sampling uncertainty. Also report the incremental result against B and explain why it warrants maintaining another frontend. Attribute changes explained by B to the Electron optimization. A single-window prototype cannot establish full-product performance.

**Windows benefit calculation.** Use the same preselected Windows hosts for the three-metric comparison. Report each host separately. The three metrics use complete installer bytes, P02 cold time to the first correct target page presented at the requested fit and readable final detail, and P02 settled whole-tree private working set at 45 seconds without further input. Measure active scrolling and the pre-retirement peak separately. They can reveal pressure failures and cannot substitute for a settled sample.

For each timing or memory outcome take the median of within-block candidate/reference ratios. Use the upper end of a predeclared 95% paired bootstrap interval, with conservative feature costs included, against 0.75. Keep G04’s absolute median separate. Show all runs and failed pairs. Do not award a vote where missing or failed observations could change it. A small sample with inconclusive precision stays unresolved. Do not repeat until it passes.

Two checks catch misleading summaries. A 60 Hz trace with 96 one-refresh intervals and four 30-refresh holds delivers 100 advances in 216 opportunities and fails G05. For G06 preselect one comparable input per independent run. Thirty warm runs provide a screen. For a formal 95% one-sided claim of at most 5% over 100 ms, use the exact binomial upper bound. Even zero misses needs 59 independent runs. Reserve confirmation for a decision that depends on it.

**Feature-complete accounting required at M09 and M10.** Price the preferred layout first. Build another only if it may change the decision. For each row retain the observed minimum, expected cost, defensible upper bound, unit, contributing build or trace and owner. Mark unresolved rows unknown. Reconcile totals against an actual package with representative resources and a reader with representative controls enabled. Do not silently fill a missing cost with zero.

| Increment | Download and installed proof | Runtime and maintenance proof |
|---|---|---|
| Shared core and isolation | Compare E using the same engine executable for separate job and viewer processes, D with duplicated static code, a single executable dispatching restricted roles, and a shared library. [Cargo.toml L11-L13](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/native/evb-engine/Cargo.toml#L11-L13) declares a cdylib. Verify exports, ABI, version pairing, signing and loader paths before pricing it as reusable. | Compare startup imports, mapping, private pages, crash domain and shutdown of each role. Test the installer lock in section 13.1. A single on-disk file can still require multiple working sets. |
| Offline defaults and assets | Include OCR models, fonts, all nine locales, icons, notices, print support, platform libraries, updater, network stack and signing. Measure the actual compressor and duplicates. | Use a release build with authentic resources. Trace what ordinary launch actually reads. Keep model loads out of blank-idle estimates unless observed. |
| Feature UI | Include workspace, sidebar, search, editing, accessible controls, OCR and cleanup UI, assistant and settings. Link representative real components. | Record paired disabled and enabled traces for startup, ordinary reading, multi-window and active features. Extrapolate only from named analogous components and disclose remaining uncertainty. |
| Optional providers | Price bundled Node plus the actual SDK and dependencies versus separate verified delivery or a proven supported replacement. Report default, first-use and fully provisioned bytes. | Include integration-disabled startup, configured offline upgrade, first provider session and helper retirement. Missing functionality cannot count as savings. |

N9 leaves 50,000,000 − 29,055,793 − (150,694,647 − 150,015,773) = 20,265,333 bytes after the engine, bundled OCR resources and observed outer overhead. The inner archive header and remaining entries still consume this allowance. This arithmetic assumes unchanged compression and wrapper. At the working base no OCR model ships (section 2.3), so G01's offline OCR defaults are no bundled model, and M00 recomputed the allowance from Stable 0.1.629: 50,000,000 − 15,884,913 − (137,560,711 − 136,881,907) = 33,436,283 bytes after the engine and observed outer overhead. The N9 figure above stays as the N9 reference. Rebuild to price each layout. Keep a separate critical-path estimate for first page. Overlapping work cannot simply be added. Reconcile measured deltas and upper estimates at M14, M19, M23 and M26. Reopen M10 when observed costs invalidate its decision.

## 7. Workspace, commands and host integration

### 7.1 Workspace lifecycle

A cold launch may carry zero, one or several targets. Queue OS activation until the coordinator can accept an open. Preserve relative order among ready items and the original invocation’s paths and working directory. A stalled first probe must allow the local second file to open. Deliver the first exactly once when ready. See [externalOpen.test.ts L558-L605](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/unit/electron/externalOpen.test.ts#L558-L605). Cover Finder, desktop-file activation, Windows Open With and drag. Distinguish an unrelated launch from an intentional duplicate view. Record how BASE resolves multiple files and rejected inputs. A malformed item cannot steal the remaining file grants. Never use transient displayed text as a key.

| Workflow | Native action and state | Acceptance scenario | Failure policy |
|---|---|---|---|
| Empty startup | Show useful keyboard-accessible empty workspace, open controls, supported recents and recovery | Cold start without network or OCR data, launch while last session unavailable | Start with recovery or empty state and an actionable explanation |
| File opening | Acquire grant, open leased source, resolve document and first view, expose operation state | Cancel in picker, open a slow book then another, drop batch, open recent identical basename | Cancel frees pending work and leaves current view and dirty state intact |
| Tabs | Separate tab title, identity, dirty state, pinned active selection, ongoing jobs | Close background tab, reorder, restore prior focus, reopen, duplicate equal paths | Late completion targets original session only |
| Splits | Link intended views, independent zoom and scroll, one mutation owner | Edit in left pane, jump right, save on right, undo on left, close one | No duplicate undo, no stale overlay, no accidental close of last owner |
| Window transfer | Create destination claimant and snapshot, keep source until acknowledgement, commit once | Move dirty tab while a render and note draft exist, fail destination before and after acknowledgement | Roll back to source or recover claimed destination. No double grant, no lost edit |
| Merge and detach | Reconcile pane IDs, display scale, monitor bounds, modal ownership and activation | Detach to second display, unplug it, merge and restart | Clamp inside available work area, preserve document and focus |
| Reading position | Choose among explicit open target, restored session, recent position and PDF opening preference using actual BASE precedence | Give each a distinct page. Compare reopen, new profile, normal launch, PDF metadata change and recovery | Personal reading position cannot mutate PDF metadata |
| Settings | One authoritative preferences store and reactive projections | Toggle theme or locale with active draft, close settings, restart, test invalid setting | Retain edits, preserve unknown data, explain read-only state |
| Sidebar | Preserve thumbnails, bookmarks, search, page labels, notes and text review state by document | Resize, switch tabs or mode, hide, reveal and transfer | View source remains attached to intended document |
| Quit | Effects enter preserve, settle, release, terminate phases | Cancel at Save As with several dirty windows and a background job | User can return to intact work, no update or discard after cancellation |

Use [registerTabsMenuBindings.ts](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/app/modules/workspace-shell/menu/registerTabsMenuBindings.ts), [useMenuSync.ts](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/app/modules/workspace-shell/composables/useMenuSync.ts), [menu.ts](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/electron/menu.ts), [editorPanes.ts](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/packages/contracts/editorPanes.ts), [windowTabs.ts](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/packages/contracts/windowTabs.ts) and [windowTabTransfer.test.ts](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/unit/electron/windowTabTransfer.test.ts) as independent reconstruction points. A detached tab transfer must carry the right working revision, drafts, point of view, navigation state and job subscription. Losing source focus cannot implicitly commit a destructive action.

### 7.2 One command model

Model command ID, invocation source, focused target, enabled/selected/visible state, localization key, accessible name, shortcut hint and pending effect. Recompute on focus or revision change. Revalidate before execution, especially after menus or dialogs stayed open. Menus, context actions, toolbar, shortcuts, accessibility and authorized assistant effects share document commands. The assistant still has separate authorization checks. Keep every unavailable action disabled or hidden as BASE specifies for empty workspace, loading, PDF, DjVu, protected copies, read-only files and save-in-progress.

- Text input takes precedence over document history. Test native Cut, Copy, Paste, Undo, Redo, Select All, IME commit and Escape in notes, search, page input, settings and assistant prompt. A pointer hover cannot steal keyboard focus. Outside Zen mode Escape dismisses the innermost temporary UI first. In focused Zen mode [hostEnvironment.ts L611-L629](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/electron/hostEnvironment.ts#L611-L629) consumes bare Escape to exit even with a nested field. Verify only one exit and no lost composing text. On macOS distinguish reader simple fullscreen from the system Spaces action in [hostEnvironment.ts L337-L382](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/electron/hostEnvironment.ts#L337-L382).
- Preserve platform modifier order, national keyboards, non-Latin key layouts, repeat behaviour, AltGr, numpad, function keys, contextual menus and system-reserved shortcuts. Test duplicate dispatch from OS accelerator plus GPUI keystroke.
- Match typography, legibility, contrast, icon meaning, spacing, pointer size, hover/selected/disabled styles, progress and destructive confirmations. Port design tokens by semantic use. Retain localization keys and pluralization where possible. Use existing language data with a tested loader. Never infer document language from UI locale.
- Preserve all supported translations, fallbacks, regional number/date formatting, theme modes and high contrast. Compare longest translated labels at OS text scale, 100–200% monitor scale and minimum supported width. Mixed-direction paths, translated dialogs, page labels and numbers need explicit checks. The [locales.ts](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/packages/i18n-app/locales.ts) registry contains en, ru, fr, de, es, it, pt, pt-BR and nl. Keep Portuguese and Brazilian Portuguese distinct. Use [design-system.md](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/docs/design-system.md) and [SettingsPage.vue](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/app/components/settings/SettingsPage.vue).
- Status and errors name the file or scope safely, explain the consequence, and offer a genuine next action. A low-memory user should not choose between unexplained GPU acronyms. Preserve retry, cancel, recover copy and reveal destination where applicable.

### 7.3 Native boundaries

| Service | Windows | macOS | Linux | Common acceptance |
|---|---|---|---|---|
| Launch and registration | Per-user NSIS and Store protocols, PDF/DjVu, Explorer combine | Finder, LaunchServices, bundle ID and document types | Installed desktop entry and MIME, multiple URLs | Cold/warm activation, Unicode, spaces, long names, missing files and second instance |
| Picker and grants | Native open/save and Explorer drag | Open/Save panels and recent-file activation | Portal or supported native picker, denied portal | Parent correct, lost focus handled, cancellation leaves no pending save |
| Clipboard | PNG and text, paste image, surrogate pairs | Pasteboard types and menu roles | X11 selection versus clipboard, Wayland ownership and portal | Copy after selection, paste after source closed, reject invalid payload without changing document |
| Display | Mixed DPI, scale change, window snaps and RDP | Retina, fullscreen Spaces, app menu, close last window | Fractional scale, compositor, titlebar, X11/Wayland focus | First and final frame alignment, restore on remaining monitor |
| Printing | Replace Chromium route with tested Win32 dialog and spool path | Retain verified Swift/AppKit PDF print helper where eligible | Tested portal or CUPS handoff with actual print dialog | Exact range, current page, print dirty state, cancel and cleanup |
| Accessibility | UI Automation, Narrator, NVDA where available | VoiceOver, full keyboard access | AT-SPI and Orca | Text and controls exposed, no invisible interception, targets reachable and activatable |

Treat the table as required behaviours and candidate mechanisms. GPUI's examples are an inventory of primitives. The native OS dispatch, single-instance routing and application semantics remain application responsibilities.

## 8. Document semantics, selection and accessibility

### 8.1 Separate visible ink, searchable text and editable input

Use one immutable text inventory per eligible text identity. Preserve source order, logical reading order, page-local text runs, font metrics, transforms, line roles and bindings to the source. Attach occurrence-aware mappings to the query normalization, UTF-16 ranges in current search results, UTF-8 byte ranges for Rust strings, grapheme boundaries, shaped clusters and visual quads. Never use string length in one coordinate system as an offset in another. Make invalid offsets explicit errors or remap them by an established boundary policy. A range cannot bisect a surrogate, combining sequence or a ligature without a documented rule.

For literal `f` in `oﬃce` the two normalized hits can share UTF-16 range [1,2), copied glyph and geometry. Preserve the ordinal separately. Navigate in both directions across a one-result window. Compare with `ffi` (one hit) and plain `office` (two distinct ranges). See [lib.rs L1863-L1938](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/native/pdf-search/src/lib.rs#L1863-L1938).

| Source | Required observation | Regression trap |
|---|---|---|
| `ܫܠܡܐ` and `ܫܠܵܡܵܐ` | Unpointed search can find both in the reference. Pointed search selects the pointed occurrence. Selecting the marked lamedh keeps its vowel. | Dropping marks to search and then copying normalized strings instead of original source |
| `oﬃce` | Query `office` maps to original [0,4) on an isolated word | Using six characters as an end index |
| `A😀` | Emoji is two UTF-16 units and four UTF-8 bytes | Losing text after the character or splitting the pair |
| `123 עולם abc` | R06 measured two disjoint rectangles for the logical substring `3 ע`. Preserve selected text through rotation. | Collapsing active selection to a single painted span. Existing saved annotation geometry may intentionally coalesce by line. |
| `日本語文` written vertically | Select just `語`, project correctly at 0/90/180/270 degrees | Assuming the advance axis is horizontal |
| OCR word with skew, marks and narrow spacing | Preserve hit location after zoom, dehyphenation policy, copy, highlight, save and reload | Matching the word in a neighbouring column or using approximate UI font advances |
| Unlabelled scan | Display image and a meaningful empty-text state, offer OCR where supported | Inventing selectable text or silently treating no zones as a search engine failure |

The current browser uses real ranges, client rectangles and DOM text measurement. See [buildHighlightQuadsFromSelection.ts L83-L125](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/app/modules/pdf-viewer/engine/annotation-highlight-geometry/buildHighlightQuadsFromSelection.ts#L83-L125), [useTextLayerSelection.ts](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/app/modules/pdf-viewer/runtime/composables/useTextLayerSelection.ts) and [graphemes.ts](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/packages/contracts/graphemes.ts). Retain the Rust search engine's mapping semantics. Make a portable test corpus containing original strings, source ranges, page transforms, query options, expected split fragments and saved quads. Include exact starts and ends, reverse drag, across-page selection, autoscroll, double click, copy over an existing highlight and cancellation while a page unmounts. Recompare with browser references using identical fonts and transformations.

**Search execution.** Preserve document versus workspace scope, match options and regex limits where supported, cancellation, batching, order, empty/invalid query handling, progress, next/previous and jump landing. Invalidate stale hits after edits, OCR, rotation of document content, deletion or reordered pages. Reuse an index only when the text identity and mapping are valid. Exercise same file twice, simultaneous queries, close during indexing, cold versus warm common and absent terms and bounded repeated-hit lists. The desktop job and browser WASM search are different paths. Neither can be removed while its consumers remain.

### 8.2 Editing surface and IME

**M03 toolkit gate before M04.** Budget an actual multiline field. GPUI provides [an example implementing input handling](https://github.com/zed-industries/gpui/blob/531fd5df2f7fb9c6f8406f885c5254dfa5755ba9/crates/gpui/examples/input.rs#L288-L390). Verify or build the complete control, including composition, undo, grapheme navigation, accessible text ranges and caret placement. Review the pinned [index and x conversions](https://github.com/zed-industries/gpui/blob/531fd5df2f7fb9c6f8406f885c5254dfa5755ba9/crates/gpui/src/text_system/line_layout.rs#L250-L308). Upstream [issue 262](https://github.com/zed-industries/gpui/issues/262) tracks mixed-direction mapping and base direction. [Issue 438](https://github.com/zed-industries/gpui/issues/438) reports reversed wrapped lines on Windows. Both were open at review. Reproduce against the locked build and record results independently.

1. At 200 logical pixels, enter `هذا نص عربي طويل لاختبار التفاف الأسطر من اليمين إلى اليسار`. Check that the first logical words remain on the first line. Change width until wrap boundaries move. Repeat with pointed Syriac `ܫܠܳܡܳܐ`, Hebrew `עולם`, Latin punctuation and digits, each alone and in a mixed paragraph with forced and automatic base direction.
2. Use real pointer selection, arrows, Shift, Home, End, delete, paste and undo across every run boundary. Compare logical substrings and visual selection rectangles with a trusted platform editor under the same font, direction and width. Check grapheme stops, both caret affinities at ambiguous boundaries, UTF-8 and UTF-16 offsets, selection after wrapping and screen-reader output. Retain exact strings and screenshots from synthetic data.
3. At M03 compose using Windows IME, macOS text services and Linux IBus or Fcitx. Move the field across display scales, commit once and cancel once. Confirm candidate bounds and accessible selection events on each platform. Assign O9 text semantics and O10 platform input and accessibility. Record implementation and ongoing cost for an adapted editor, an upstream patch or a native field. A broken common editing path blocks M04 until a bounded repair or F passes. M08 then proves the full PDF transaction, including vertical text handling where applicable.

Keep a focused editor transaction separate from committed document edits. Offer selection, marked range, point-to-index, selection rectangles and candidate bounds to the platform text service. Capture preedit updates without pushing one PDF mutation for every composing keystroke. Commit or cancel once according to reference behaviour. A focus transfer to Save, OS dialog, another tab, screen reader or shutdown must resolve the draft explicitly. A crash checkpoint may need to retain text that has not reached the document history.

- Exercise Japanese composing `に → 日本 → 日本語`, a dead-key accent, an emoji and a Syriac note using real Windows IME input. Repeat with macOS text services and Linux IBus/Fcitx on both window systems. Log semantic events and bounds, avoiding private text.
- Reposition candidates during zoom or monitor changes. Test reconversion, Cancel, selection replacement, paragraph breaks, Escape, undo before commit and undo after commit. No keydown fallback may double-insert a committed character.

Separate preedit, replacement of previously committed text and portable PDF appearance. Probe reconversion from a prefilled field on [GPUI events.rs L149-L174](https://github.com/zed-industries/gpui/blob/531fd5df2f7fb9c6f8406f885c5254dfa5755ba9/crates/gpui_platform_windows/src/events.rs#L149-L174) and [GPUI client.rs L2296-L2369](https://github.com/zed-industries/gpui/blob/531fd5df2f7fb9c6f8406f885c5254dfa5755ba9/crates/gpui_platform_linux/src/linux/wayland/client.rs#L2296-L2369). Their composition event paths alone cannot prove surrounding-text support. In a local call to the pinned [firstUnsupportedAnnotationCharacter.ts L30-L47](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/packages/contracts/firstUnsupportedAnnotationCharacter.ts#L30-L47), `é` and `ܫܠܵܡܵܐ` passed coverage while `に` and `日本語` returned the first unsupported character. Require a successful Japanese field edit, a clear refusal without losing the draft for an unsupported new PDF appearance, and a supported composed FreeText save with independent readback. Retaining an existing appearance is a separate case.
- Distinguish UI fallback fonts, invisible text metrics, embedded PDF fonts and portable FreeText appearance programs. Validate coverage before committing an unsupported glyph. Use [annotationFontCoverage.json](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/packages/contracts/annotationFontCoverage.json), [firstUnsupportedAnnotationCharacter.ts](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/packages/contracts/firstUnsupportedAnnotationCharacter.ts) and [nativePdfTextBoxAppearance.ts](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/packages/contracts/nativePdfTextBoxAppearance.ts). Reopen in another reader. Rasterizing a popup is not a valid portable annotation.

### 8.3 Accessibility as document functionality

The [upstream AccessKit guide](https://github.com/zed-industries/gpui/blob/0ca31732c30d6992615bc084acc6fcb2a7b36e8c/docs/src/app/accessibility.md) describes native adapters. Report R07 distinguishes released 0.3.0 from later Windows focus, bounds, text scale and list fixes. Test the actual pin before selecting patches. Stock pixel canvases carry no complete document tree. Create stable element identities, expose semantic roles and appropriate actions, and bind accessibility activation to normal command dispatch.

| AT case | Expected observation |
|---|---|
| AT01 keyboard-only start | Reach Open, Recents, settings, toolbar groups, sidebar, document, active tab, split and system menu in deterministic order. No dead end after closing a modal. |
| AT02 document semantics | Tagged heading and link exposed with correct name, destination action, order and bounds. Untagged text remains usable. An image-only page is labelled accurately, without fabricating structure. |
| AT03 virtualized navigation | Move among page thumbnails and search hits offscreen. Expose current index/count correctly, materialize on focus and avoid duplicated actions after layout retry. |
| AT04 selection and editor | Announce selected text and caret, update bounds with DPI/scroll, expose editable name and error. A highlight, a note and an underlying text run remain distinguishable. |
| AT05 long operations | Progress is available without flooding speech. Announce completion, cancellation, download failure and recovery while keeping the interaction focus stable. |
| AT06 reduced motion and contrast | Respect OS preferences where applicable, maintain focus indicator, text scaling and distinguish selection/disabled state without relying on colour alone. |
| AT07 reload and transfer | Restore focus to an existing accessible control after tab movement, device reset or document change. Retire obsolete nodes and stale commands. |

Capture a semantic tree and action trace plus a short observed real-screen-reader transcript per supported platform. Test with the reader active at launch and attached later. Measure cost of the semantic tree on a thousand-page book. Virtualize distant children without losing the accessible route to them. Establish whether stable nested structure and selection require upstream support before committing to the full widget rewrite.

Use the two-book [documentSplitTaggedAccessibilityUi.test.ts L33-L135](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/integration/browser/documentSplitTaggedAccessibilityUi.test.ts#L33-L135) generator for AT02. Activate each tagged link and require page two of the correct book even when object IDs collide. The Appendix C table fixture supplies table evidence only. Local structure inspection found 12 rows and 24 data cells, with a root-type warning. Do not infer heading or link coverage from it.

## 9. Editing and document operations

### 9.1 History and annotations

Maintain one ordered sequence of semantic transactions per working document, with reversible transitions for page mutations, metadata and annotations. A view may have independent navigation and a focused input may have local undo. Preserve the existing ordering where sources interleave. Freeze a frontier when Save starts, record only committed changes through that frontier and rebase later operations by durable identity. The saved file does not contain every detail of the editing session. The proposed coordinator must reproduce [annotationSavePlan.ts](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/app/modules/pdf-viewer/annotations/persistence/annotationSavePlan.ts), [nativePdfIdentityBindings.ts](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/packages/contracts/nativePdfIdentityBindings.ts) and [useWorkspaceMetadataHistory.ts](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/app/modules/workspace-shell/composables/useWorkspaceMetadataHistory.ts).

Match [useWorkspaceCommandLedger.ts L17-L66](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/app/modules/workspace-shell/composables/useWorkspaceCommandLedger.ts#L17-L66) at the actual boundaries. Alternate sources. Compare 128 and 129 commands and total declared costs at 32 MiB and one byte above. The oldest entries retire first and the newest remains undoable even alone above budget. Verify redo and single disposal. These are command costs, separate from measured memory.

| ID | Exercise | What an independent reader or user must observe |
|---|---|---|
| ED01 | Highlight, underline, strikeout and squiggly across multiple lines and rotations | Original text, correct page, colour, quad geometry and selectable underlying text survive save and reload |
| ED02 | Sticky note or comment with replies, changing content and position | Correct semantic target across rewritten object references and reply relationships, focus and history after external readback |
| ED03 | FreeText, styles, line wrapping, rotated and RTL content, resize then undo | Visual appearance is portable, supported text remains text, unsupported glyphs get a clear refusal |
| ED04 | Ink, many strokes, pressure-capable input if supported, shape resize and deletion | No dropped end points, no duplicate appearance, bounded save and consistent transform |
| ED05 | Shapes, arrows, line endings, fill, opacity, stamp and pasted image | Handle geometry equals exported geometry. Embedded assets survive deletion of original clipboard or source file. |
| ED06 | Create then delete before first Save, edit a previously saved element, undo across saves | No ghost object, orphan reply or wrong ID. Repeated save does not duplicate content. |
| ED07 | Reorder, rotate or remove pages containing annotations after Save | Persist surviving references and destinations, invalidate removed targets, preserve signatures policy and undo mapping |
| ED08 | PDF with existing form values, link button and signature widget | Preserve appearances and unrelated fields. Follow allowed navigation, no unexpected editable controls. |
| ED09 | Linked viewers, metadata and ink edited in alternating panes | One shared semantic sequence, independent focus and zoom, no duplicate undo when an accelerator fires |
| ED10 | Autosave or recovery checkpoint while adding an image or editing inline text | Recovered copy includes the draft once with its media and pending intent. Clean original remains untouched. |

R09's positive control edited note `16 0 R` to `ܫܠܡܐ · שלום · café`, saved, reopened, saved an inverse, reopened and saved a redo. Sizes were 5,217, 5,871 and 6,621 bytes. Two unrelated fields survived. Each previous file remained an exact prefix for that incremental example. Require the behavioural sequence. Do not require all Save As or optimized rewrites to preserve a prefix. Undo after a save can require a new semantic write. It must never truncate the external file to a guessed byte count.

Two short controls close gaps in ED07 and ED08. Merge two copies of the same annotated chapter with independent uneditable page markers. Edit one highlight, reorder chapters, save, undo and reopen. Find it by chapter marker and reply relationship. A parser ID or indirect object number can now identify the other chapter. For ED08 use a file with a genuine navigating push button and a noninteractive signature widget alongside the ordinary fields control. Activate the link before and after save per [annotationElements.ts L279-L317](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/app/modules/pdf-viewer/runtime/rendering/pdf-annotation-layer/annotationElements.ts#L279-L317). Leave that subcase open until a real file passes.

**Scope check.** The current production call sets [usePdfAnnotationLayerRenderer.ts L492](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/app/modules/pdf-viewer/runtime/rendering/usePdfAnnotationLayerRenderer.ts#L492) to `renderForms: false`. Preserve field values, widget appearances, signature protections and link behaviour. General new form filling, new signature creation and new supported formats are separate feature decisions.

### 9.2 Structure and metadata

- **Page operations.** Preserve page insertion, extraction, removal, reorder, rotate, crop/uncrop, combine and supported split operations. Test first/last pages, duplicates, disjoint and inverted range input, invalid page zero, deletion leaving no page, odd spread, extension mismatch, overwrite refusal and cancellation. Translate at the operation boundary. Extract, delete and reorder page lists are one-based. [pageStructure.ts L91-L113](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/electron/features/page-ops/main/pageStructure.ts#L91-L113) and [crop.ts L85-L140](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/electron/features/page-ops/main/crop.ts#L85-L140) send zero-based rotation and crop indices, including crop removal. On three visibly numbered pages, extract page 1 with `pages:[1]` and mutate it with index 0. Repeat on page 3 with index 2. Reopen and verify all unaffected pages. Keep view rotation separate from document rotation.
- **Mapping.** Capture input-to-output page correspondence, including one-to-many, removed and unchanged pages. Update visible location, annotation ownership, selection, linked tabs, bookmarks, page labels, opening destination, search and OCR. Keep an existing untouched destination's kind and payload. Do not normalize a remote or named destination to a local page while renaming a neighbouring bookmark.
- **Printed folios.** Test roman front matter, body starting at an offset, repeated labels, prefixes, sparse ranges, upper start limits, leading zeros where accepted and the physical-page fallback. Preview the normalized labels, edit at a caret, save, reopen and inspect actual catalog entries. Page labels do not replace ordinal page identity.
- **Bookmarks.** Create, rename, nest, drag, remove and restore. Exercise Unicode, named, indirect and remote destinations, explicit coordinates and collapse state. Validate untouched structure independently. A selected thumbnail cannot implicitly retarget a bookmark.
- **Open destination and reader position.** Apply, modify and clear a PDF's opening destination. Compare fresh profile, prior personal position and crash restore. Log the reason for the location that won. A normal reading session cannot mark a document dirty.
- **Signed, protected and damaged inputs.** Use disposable test copies with valid owner permission. Keep user cancellation of password prompts distinct from damaged input. Preserve the current protected-original refusal across real paths and aliases, after reopening and crash recovery. Do not persist plaintext passwords in manifests, logs or support bundles. Explicit Repair and Save must display its result and validation. A repaired working copy is never a silent replacement of the source.

### 9.3 Durable export and processing jobs

| Job family | Existing authority to keep | Host work that must be ported | Probe before acceptance |
|---|---|---|---|
| Images to PDF and combine | Rust job and import policy | Multi-file sort/reorder, dimensions and DPI, conversion progress, per-file refusal and publication | PNG, JPEG, JP2, TIFF and multipage TIFF, BMP, WebP, GIF, mixed PDF and images, corrupt middle file |
| Optimize | Rust candidate inspection and optimization | Dialog defaults, lossless versus user-selected lossy settings, size estimates, previews, cancellation, copy handling | Same-size candidate refused where shrink is required, source unaltered, preserved structure, compare decoded pixels and measured output |
| DjVu conversion | Native DjVu conversion and outline mapping | Authorized components, page choices, mode, cancellation, background completion and open destination | Compact versus direct fallback, DPI and bookmarks, missing sibling, explicit warning about source text |
| Image export | Existing raster, encoder and file limits | Page/range UI, PNG/JPEG/TIFF and multipage file selection, progress, destination collision policy | Reopen in independent decoder, check page count, dimensions, alpha, colour, per-file completion and recovery state |
| DOCX | Existing OCR layout and streaming writer behaviour | Source catalog, revisions, text review, structured projection, bounded chunks and commit/cancel split | Independent ZIP and XML parse, headings, table coordinates, bidi, cancellation before and after commit |
| Print | Rust preparation, existing macOS helper where eligible | Native dialogs, driver handoff, spooler cancellation, temporary leases | Compare PDF/printed output for current page, selected pages, spreads, auto-fit, scaling, rotation, annotations, DjVu |
| Search and indexing | Rust matching and persistent index policy | Bounded previews, job progress, result navigation, invalidation, active tab switch | Rare, frequent and absent queries while saving, no stale hit after OCR |
| OCR and scan cleanup | Existing Rust jobs and quality baselines | All user decisions and recovery, model delivery, structured export and placement | Section 11, including difficult real books and protected metadata |

Use [formats-and-languages.md](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/docs/user/formats-and-languages.md) as the format contract. JP2 admission is restricted to supported 8-bit grayscale or RGB without transparency with original compressed data preserved where promised. Save As and Optimize do not promise linearization. A DjVu conversion can preserve bookmark destinations while omitting the original text layer. Show the appropriate OCR route instead of reporting false text parity.

## 10. Persistence, recovery and failure containment

### 10.1 File model and compatibility

At BASE, [manifest.ts L1-L87](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/packages/document-store/manifest.ts#L1-L87) defines a version 1 manifest, revision files, byte prefixes, identity and recovery fields. [documentStore.ts](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/electron/file-access/documentStore.ts), [documentDirectory.ts](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/packages/document-store/documentDirectory.ts), [openDocument.ts](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/packages/document-store/openDocument.ts) and [nodeStorePort.ts](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/packages/document-store/nodeStorePort.ts) implement the behaviour. The proposed Rust store must be checked with real prior fixtures and the old decoder. Matching JSON names alone does not prove file semantics.

| Persisted object | Invariant to carry | Failure drill |
|---|---|---|
| User-data directory and identity | Resolve exactly the previous installation's OS-specific location. Preserve permissions, case, profile variant and app identity. | Upgrade under custom directory, non-ASCII username, moved home, unavailable volume and Store virtualization |
| `settings.json` | Serialize mutations, preserve unknown compatible values and validate version. Distinguish bad data from access failure. | Unsupported schema, malformed JSON, read denial, transient I/O, simultaneous changes and interruption during replace |
| `recentFiles.json` and document references | Read legacy `electron` references, keep equal basenames distinct, retain recovery routing and positions | Same basename on two volumes, deleted, renamed and protected files, clear history without deleting documents |
| Document directory | Stable directory ID, validated extension, monotonic revision ID and exact prefix length. Do not infer committed length from file size. | Partial append, stale file, interrupted open normalization, missing materialized revision 1 |
| Revision 1 and history | Preserve witness-only destination revision until an independent copy is required. Distinguish staged and committed foreign state. | External modification during undo, moved destination and competing save |
| `ti1` and OCR flags | Reuse text identity only for proven text-preserving edits. Keep open-only and committed OCR semantics. | Recover a partly prepared OCR, undo and rerun search, compare text inventory |
| Drafts, media, scan records | Immutable draft references belong to a specific working revision. A referenced file survives a sweep. | Missing image asset, interrupted checkpoint, scan preview restored after tab transfer |
| `pendingPublish` and `unsettled` | Destination, temp, baseline and resulting witness identify an unresolved effect. Preserve earlier unresolved records. | Crash while destination unavailable, later save, revisit first destination after reconnect |
| Window workspace checkpoints | Preserve live, claimed, restoring and discarded semantics independently of Electron objects | Crash during claim, two windows race to restore, second launch with the same registry |
| Signed original registry | Preserve raw, normalized, resolved and available file identity where applicable | Symlink or hard link, path case, replacement, user chooses original via Save As |
| Provider and token stores | No new default consent, no silent credential export or global configuration rewrite | Available and unavailable secure storage, denied permission, voluntary reauthorization |
| Update state | Preserve user channel, pending version and attempt accounting | Partial update, old-version restart, bad feed, channel switch and successful later launch |

**Provider boundary.** [assistantInstances.ts L164-L181](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/electron/features/agent/assistantInstances.ts#L164-L181) uses Electron safeStorage and excludes Linux basic_text for new encryption. [assistantInstances.ts L747-L784](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/electron/features/agent/assistantInstances.ts#L747-L784) reads protected environment values and launch arguments. Treat legacy ciphertext as opaque. Availability of platform secret storage says nothing about compatibility with an existing Electron blob. Never overwrite legacy encrypted fields with native values.

For M23 use disposable accounts and synthetic secrets. Preserve the original `providers.json` byte-for-byte and keep native changes in a separately versioned store keyed by profile, provider instance and field. Use an OS-protected secret reference. Require explicit reauthorization for incompatible protected entries. Denied or unavailable storage keeps that provider disabled with a repair action. Never materialize a plaintext migration file. If seamless transfer is required, design a consented handoff using the supported legacy reader, and ask the owner before enabling it. M23 must prove that rotation, deletion, sign-out or revocation cannot silently reactivate an old credential in a fallback. Block that transition unless the compatible recovery build respects later disablement and requires fresh consent. Test both directions, locked keyring, absent backend, failed write and cancellation. Compare synthetic outcomes without logging values.

Candidate pilot profiles are isolated copies created under exclusive access with synthetic or approved test data. Read legacy formats before enabling native writes. Copy-on-write migration records need version, source identifier, complete set of referenced files, verification result and a durable finish marker. Avoid copying arbitrary old state from a path embedded in untrusted JSON. Never interpret a relative identifier as an unrestricted path. Maintain a nonmutating inspection mode and explain unsupported versions without letting the old app quarantine a new profile.

**A profile copy alone does not isolate recovery.** Ordinary [documentDirectory.ts L413-L471](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/packages/document-store/documentDirectory.ts#L413-L471) can resolve pending publication through [documentPublication.ts L142-L184](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/electron/file-access/documentPublication.ts#L142-L184) at a path outside the copied tree. For U1 use [manifest.ts L151-L157](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/packages/document-store/manifest.ts#L151-L157) decoding with no recovery writes. Check destination absence or digest, named stage and displaced original as well as the profile. For U2 create the entire transaction with disposable external paths, including any linked file and backup. Run actual recovery there. Retain the greatest referenced prefix including redo, even when the current revision is shorter. Never use the physical file length alone to choose a truncation point.

### 10.2 Save transaction and crash points

Read [workingCopySave.ts L46-L107](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/electron/features/documents/main/workingCopySave.ts#L46-L107), [nativePdfMutationSaveHandlers.ts](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/electron/features/documents/main/nativePdfMutationSaveHandlers.ts), [signedOriginalProtection.ts](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/electron/features/documents/main/signedOriginalProtection.ts), [atomicReplace.ts](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/electron/utils/atomicReplace.ts) and [contentWitness.ts](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/packages/document-store/contentWitness.ts). The following is a proposed equivalent state machine. Do not replace it with a boolean Save result.

1. **S0 reserve.** Resolve document, source authority, write purpose, target identity, current revision and save frontier. Serialize competing mutations to the same destination across documents. Acquire a lease for every input until settlement. Check signed-original policy before creating a destination.
2. **S1 freeze.** Finish or capture active composition and drafts as the normal action requires. Freeze the edit set and required assets. Later edits get later IDs and remain dirty. Cancel before further effects without changing the original.
3. **S2 stage.** Apply the engine operation to a private destination. Verify the exact report, source revision, expected page and geometry changes, application identity bindings, conformance result and permitted size/optimization policy. Failed or stale output never becomes the selected working revision.

   **S2a working commit when Save carries edits.** [documentDirectory.ts L914-L950](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/packages/document-store/documentDirectory.ts#L914-L950) first applies the accepted mutation. Make the new working token visible once, invalidate old readers and consume the materialized draft before external publication. A later destination conflict leaves that working revision dirty and available for Save As. A stale submission never reaches this point. A Save without new edits needs no artificial revision. Compare [documentStore.test.ts L339-L363](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/unit/electron/documentStore.test.ts#L339-L363) and [documentStore.test.ts L404-L423](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/unit/electron/documentStore.test.ts#L404-L423).
4. **S3 prepare publication.** Establish the authorized destination, sibling staging file and required journal information before destructive effects. Record the baseline witness and eventual candidate witness. Honor the prior protocol for pre-existing unknown publishes. Never assume a temp path within system scratch is on the target volume.
5. **S4 commit.** Recheck destination and grant, retain displaced bytes when required, use the tested atomic replacement or guarded platform-specific sequence. Ensure the durability contract is supported by the actual filesystem. Distinguish logical replace, flushing and recovery. A late cancellation cannot unwrite an externally committed file.
6. **S5 acknowledge.** Record destination identity, history, visible and durable revision, pending/unsettled status and saved frontier. Notify interested observers of publication without duplicating the working-token change. If refresh fails after publication, show the committed state with an explicit warning and keep recovery data.
7. **S6 release.** Retire obsolete files only when no manifest, journal, history, job, restored view, print operation or transfer still names them. Cleanup failures must not change a committed outcome to an assumed failed save.

| Injected interruption | Required result on next start | Forbidden response |
|---|---|---|
| Before S2 or while writing private output | Original unchanged, prior acknowledged revision and recoverable drafts available | Adopt partial bytes or mark the session clean |
| Candidate validated, manifest not yet ready | Recovery retains the old reference and identifies an unclaimed stage | Delete an unknown file merely because its name looks temporary |
| After intent record, before replacement | Inspect witnesses and temp, distinguish no external commit from uncertainty | Blind retry to a now-different destination |
| Replacement done, acknowledgement lost | Detect candidate witness, settle or present uncertainty without overwriting a newer change | Publish a second time or discard recovery |
| External writer raced replacement | Preserve competing bytes and report kept location when that outcome occurred | Treat every failed UI result as proof nothing reached disk |
| New edit B while A publishes | Reopen shows A, live B stays dirty, further Save persists A+B precisely once | Clear all dirty flags because one operation returned success |
| Power loss with Windows replacement journal | Run compatible recovery before treating missing destination as new | Create defaults over a recoverable original |
| Network volume disconnected | Retain unresolved record and local changes. Reconcile after remount. | Manufacture success, auto-delete or enter unbounded retry |

A concrete BASE case can have `ok=false`, `reason=original-changed` and `externalWriteCommitted=true` with a kept file. Another can be successful externally with `workingCopyRefreshed=false`. Preserve both. Tests must inspect destination bytes, retained files, user message, dirty state and a subsequent launch. An in-process returned success is insufficient evidence.

**Transport edge to reconcile.** Audit [serializedPdfPersistence.ts](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/electron/features/documents/main/serializedPdfPersistence.ts) and [documentPersistenceFrames.ts](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/packages/contracts/documentPersistenceFrames.ts). A native direct write can remove sender plumbing while retaining the stage contract. Translate frame sequencing, offset validation, received-length and integrity checks, phase-specific errors, timeout and ownership into the replacement. Keep the independent hash or decoded-file assertion in tests. Exercise a truncated producer, a cancelled consumer and a late finish after the originating view closed.

**Compatibility route.** Store new native-only preferences under an isolated versioned namespace during coexistence. Keep a deliberately small interoperability format for material that must survive the supported return route. Verify every field and byte prefix on both sides, including settings that the old reader would quarantine. If compatibility is impossible for an operation, restrict the pilot to private copies until an export or recovery reader exists. Never run an older binary against the only copy of an unknown profile to find out.

### 10.3 Shutdown and worker failures

Reference contracts include [shutdown.ts L5-L31](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/electron/bootstrap/shutdown.ts#L5-L31), [processDeathRecovery.ts](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/electron/processDeathRecovery.ts), [workspaceCheckpointStore.ts L51-L68](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/electron/workspaceCheckpointStore.ts#L51-L68), [unhandledRejectionRecovery.ts](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/electron/unhandledRejectionRecovery.ts) and [engineCheckpoints.ts](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/electron/utils/engineCheckpoints.ts).

- Gate new mutations and reject new provider effects before shutdown. Reconcile pending prompts, focus and write drains with every owner. Preserve before best-effort cleanup. A cancelled or retryable graceful quit returns the application to a usable state with no installer launch.
- [shutdown.ts L5-L16](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/electron/bootstrap/shutdown.ts#L5-L16) and [shutdown.ts L87-L142](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/electron/bootstrap/shutdown.ts#L87-L142) distinguish three clocks. Graceful quit waits for individually bounded preservation work before starting cleanup (20 s with a further 3 s force margin). The 90 s term contributes to the fatal 113 s deadline. It imposes no global graceful preservation cutoff. System shutdown has its own 4.5 s deadline. Hold preservation open in each mode and verify which clock fires, plus cancellation of queued install or relaunch. Keep incremental checkpoints.
- A native UI crash can take down every window in the process. Retain per-session journal boundaries and exercise external process death, worker crash, process-tree cleanup, UI restart and device loss separately. Test a native equivalent of the current two-GPU-failures-in-five-minutes rule. Chromium switches apply only to the existing shell.
- For a long job, lease immutable inputs and checkpoint at defined boundaries. Record attempt ID, relevant options, input fingerprint, engine and model compatibility. Never treat stale scratch as a current result. Cancel cooperatively and escalate only inside the owned worker tree when necessary. Validate an output before publishing. Retain completed but unconsumed output according to the operation's acknowledgement contract.
- Simulate ENOSPC, ACL denial, lock conflicts, interrupted rename, long and Unicode paths, network disconnection, read-only media, duplicate instance and out-of-order job completion. Use sacrificial copies with independent hashes. Verify fresh-process recovery and old-reader compatibility before removing the test profile.
- Audit abandoned working directories conservatively. The sweep must understand pending publication, foreign revisions, draft and media references, claims, active jobs and old-format state. No time-only deletion of possible user work.

## 11. OCR, scan cleanup, print and export gates

### 11.1 OCR quality is a release condition

Keep the source pixels, orientation, preprocessing, model bytes, engine build, language order, recognition policy, page selection and decoding settings fixed for comparisons. A smaller binary achieved by dropping offline models or reducing OCR quality is a different product. See [ocrLanguages.ts](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/packages/contracts/ocrLanguages.ts), [ocr-quality-corpus.json](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/scripts/fixtures/ocr-quality-corpus.json), [test-ocr-quality-corpus.mjs](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/scripts/test-ocr-quality-corpus.mjs), [runOcrJob.ts](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/electron/features/ocr/pipeline/runOcrJob.ts) and [readOcrLayerLayout.ts](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/packages/ocr-core/readOcrLayerLayout.ts).

1. **Model delivery.** At BASE English and Russian ship and work offline on desktop. At the working base every model downloads on demand and stays in user data for offline reuse (section 2.3). Match the working base, as M00 records it. Verify presence, compatibility and identity of all required sublanguages. For a downloadable model test first use, interruption, damaged cache, cancellation, retry, disk full, offline restart and atomic activation. A previous usable model remains usable until the new one passes verification. No model load belongs on the blank shell's critical path.
2. **Chooser.** Exercise one through four languages, primary promotion, removal and search with diacritics. Preserve the existing indications about mixed scripts and added passes. A translated name cannot serve as a model key.
3. **Recognition.** Run the existing required quality corpus and difficult secondary fixtures for actual historic print, Syriac, Hebrew, Greek, Arabic and degraded or mixed pages. Track each language, character/word error, critical tokens, omissions, reading order, word bounds and confidence. A mean improvement cannot cancel a failed language. Establish existing variability first. A UI-only change has no justification for worse input pixels or recognition.
4. **Admission and scheduling.** A user starts OCR on selected pages, edits another book, puts the first tab in the background, then returns. Report stage, meaningful progress, current selection, language order, stop and resume state. Cancellation at model load, page processing, candidate validation and adoption must not claim success or publish a partial result. Exercise conflict with a subsequent page edit.
5. **Layer publication.** Test replacing a prior invisible layer, retaining visible born-digital text, preserving embedded annotations, generating a searchable copy, and a page with no recognized words. Inspect reopened text, bounding geometry, duplicate coverage, hidden/visible behaviour and content outside the selection. Check with both the application reader and an independent parser. Verify that text identity changes only when justified.
6. **Review and export.** Compare copy and DOCX against the reviewed draft. Compare PDF search and selection against the committed revision. For a supported structured layer, `Chapter → Section` may be applied explicitly. Before Apply the PDF stays unchanged. `Chapter → Next chapter` changes the token count and remains export-only. Verify omission of Apply, preservation of the original and post-Apply reopen separately. See [textReview.ts L111-L142](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/app/utils/textReview.ts#L111-L142). Confirm page ordering, headings, reading order, tables, language runs, direction and cancellation across a long document.
7. **Model and job privacy.** No document uploads or assistant invocations as a side effect of OCR. A model download fetches model material only. Scrub path, image, text and model-cache details from diagnostics.

For [electronApiOcr.ts L187-L197](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/packages/contracts/electronApiOcr.ts#L187-L197) exercise each policy against a genuinely usable current EVB layer, e.g. `Chapter / Alpha / Bravo`. Missing-only should skip it, replace-EVB should process it and replace-all requires acknowledgement. Check a mixed book against [selection.rs L48-L94](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/native/ocr-policy/src/selection.rs#L48-L94) and preserve born-digital text. The earlier `Chapter / A / B` structure fixture has mostly single-letter tokens and cannot alone prove the skip path.

**Required R15 counterexample.** Generate two 540×700 image PDFs from the same raster showing Chapter, A and B. Give both the same recognized words, positions, directions and spacing. Write one as body-only and one as a heading plus two cells in row 0 of the same table. Reopen each output and derive DOCX from readback. Expected invariants are visually identical PDF pages and identical plain text, with a level-1 heading, one table and two cells only in the structured DOCX. Inspect `word/document.xml` independently. The reported original control had no OCR. The first two lines of a plain-text dump cannot establish the required structure. Preserve [docxStreaming.ts](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/app/utils/docxStreaming.ts), [useDocxExport.ts](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/app/composables/useDocxExport.ts) and [docxExportStream.ts](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/electron/features/documents/main/docxExportStream.ts) behaviour, including commit versus cancel.

### 11.2 Scan cleanup

Use [what-scans-work.md](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/docs/user/what-scans-work.md) as the normative input class. The reference exercises dense text at 300–600 DPI and generally a canonical 150-DPI analysis plane, reduced where source resolution or the raster cap requires it. Preserve content box, gutter and ink, scale, background tone, canvas, page correspondence and source-preserving routes. A GUI rewrite must not tune recognition or silently change processing settings to improve a timing graph.

| ID | Fixture or action | Acceptance evidence |
|---|---|---|
| SC01 | Uneven paper, faint pencil, bleed-through, coloured stamp and marginalia | Preserve protected marks and tone according to named corpus oracles. Compare both preview and saved output. |
| SC02 | Single page, paired spread, gutter shadow, inserted blank and uncertain crop | Correct split order and per-leaf mapping, no speculative loss of unresolved content, user override lasts through review |
| SC03 | Auto versus explicit Wolf and Sauvola | Effective settings in the engine agree with UI selection. Compare the affected threshold and stroke cases independently. |
| SC04 | Low-DPI oversized page and ordinary high-DPI book | Correct physical size, scale, bounded allocation, deterministic result when raster limits apply |
| SC05 | Born-digital content alongside scans | Preserve vector content through the supported lossless route, handle mixed pages intentionally, warn about materially changed outputs |
| SC06 | Content box and placement changed manually after detection | Preview geometry and final ink location agree. Late detection cannot overwrite a newer manual decision. |
| SC07 | Existing OCR, annotation edit, bookmarks, named or explicit destinations and page labels | Reopen and compare final annotation graph, hidden text, remapped outline, labels and page count |
| SC08 | Switch, close, transfer or recover tab during detect and convert | Restore review records and settings tied to the right revision. A stale preview cannot become final output. |
| SC09 | Cancel, fail, resume with changed options or model | Reuse only compatible work. Original remains intact. Show the exact next recoverable action. |
| SC10 | Grayscale and colour originals, multiple crops, photo illustrations and maps | Compare representative tone ramps, images, fine rules and ink histograms as well as dimensions and page count |

For SC10 explicitly select Mixed with no recorded foreground decision. [document_analysis.rs L883-L889](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/native/scan-cleanup/src/engine/render/document_analysis.rs#L883-L889) requires measurement in this case. Preserve absent versus false through review and reopen. Inspect the saved soft edges and compare the [job_tests.rs L352-L390](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/native/scan-cleanup/src/job_tests.rs#L352-L390) control. A correct Auto preview alone cannot close this case.

Preserve detection, workspace, preview and run lifetimes independently. Current witnesses include [useScanCleanupDetectionSession.ts](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/app/modules/scan-cleanup/composables/useScanCleanupDetectionSession.ts), [useScanCleanupWorkspaceSession.ts](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/app/modules/scan-cleanup/composables/useScanCleanupWorkspaceSession.ts), [useScanCleanupPreviewSession.ts](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/app/modules/scan-cleanup/composables/useScanCleanupPreviewSession.ts), [useScanCleanupRunSession.ts](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/app/modules/scan-cleanup/composables/useScanCleanupRunSession.ts) and [scanSession.ts](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/packages/document-store/scanSession.ts). An open review may outlive an active view. Completed, paused or unconsumed work needs a named owner.

### 11.3 Print and offline exports

The Windows and Linux print path is a high-risk dependency because the current host can create a Chromium print window or raster HTML. macOS already has a separate helper for ordinary native PDF print. Review [print.ts](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/electron/features/documents/main/print.ts), [buildPrintablePdfPath.ts](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/electron/features/documents/main/buildPrintablePdfPath.ts), [printHandoff.ts](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/electron/utils/printHandoff.ts) and [printHandoffRasterCutover.test.ts](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/unit/electron/printHandoffRasterCutover.test.ts). A file association that opens a different viewer is not a complete replacement.

- Prepare an immutable, revision-correct print snapshot including eligible pending edits. Preserve selected ranges, physical page numbers versus labels, current page, ordering, orientation, fit, spreads, aspect, page boxes and user choices. Print cannot implicitly commit edits to the original.
- At M09 print the same marked document on Windows, macOS and Linux through their respective platform paths. Test a real print dialog with a controlled PDF or spool destination and a second driver. Record driver name, paper and printable area, page count, geometry and cancellation. Evaluate direct vector-capable system handoff where supported and a bounded per-page raster fallback where necessary. Do not assume every printer accepts raw PDF. Bound print-time DPI and memory with quality checks for fine ink.
- On macOS verify the helper is signed, correctly parented, sees the prepared file and returns a meaningful result. On Linux verify portal/desktop and queue behaviour on X11 and Wayland. Distinguish no service, denied permission, user cancellation, accepted spool job and completed physical output. Keep files leased through the actual consumer lifetime.
- Test independent TIFF page count and orientation, PNG alpha and JPEG quality on the selected range. Preserve output naming, conflict choices, typed destination handling and refusal before unsupported overwrites. A batch must disclose what completed if interrupted. Do not report an all-or-none transaction unless the filesystem implementation supports it.
- Do not expand optimization scope. Match BASE lossless structural rewriting and size policy, estimates, previews, preservation checks and user-selected lossy settings. Distinguish Save, Save As, Optimize and Repair. Compare a larger invalid candidate, valid smaller replacement, encrypted source and destination failure.

For E160 and P12 check the identity and order of **every** selected sheet at preparation and delivered output. A correct first sheet can hide a duplicated, reversed or blank second sheet. For batch image export force the second promotion to fail. Distinguish successful removal of new files, preservation of an external writer’s bytes alongside a recoverable old copy, and failed restoration requiring restart. Inspect paths and user guidance against [imageExport.test.ts L344-L404](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/unit/electron/imageExport.test.ts#L344-L404) and [imageExport.test.ts L487-L528](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/unit/electron/imageExport.test.ts#L487-L528).

## 12. Assistant, external automation, privacy and trust

### 12.1 Keep the two opt-ins separate

Reference [assistant.md](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/docs/user/assistant.md), [mcp-clients.md](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/docs/user/mcp-clients.md), [mcpServer.ts](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/electron/features/agent/mcpServer.ts), [workspaceBridge.ts](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/electron/features/agent/workspaceBridge.ts), [documentWorkspaceAgentActionRegistry.ts](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/app/modules/workspace-shell/agent/documentWorkspaceAgentActionRegistry.ts) and [assistantMcpSessionScope.ts](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/electron/features/agent/assistantMcpSessionScope.ts). Work offline with both switched off. Exercise the four combinations of enabled flags with process and loopback observations. Ordinary reading, export, OCR, search and scan cleanup cannot start a provider or depend on its installation.

| Integration | Current observable | Required native proof |
|---|---|---|
| External server | Local bearer-authenticated service, packaged port 38671 and development 38672 by default, explicit override, tools/resources/prompts and health | Capture a sanitized contract inventory from the pin. Exercise auth denial, identity, exact client-visible names, scope control, cancellation, stale document and disable/re-enable. |
| Legacy stdio configuration | May store the executable, `app.asar/scripts/evb-mcp-proxy.mjs` argument and `ELECTRON_RUN_AS_NODE=1` | Run a copied legacy config in a disposable account. Support the exact legacy invocation through a tightly recognized compatibility mode or verified migration, without evaluating arbitrary script paths. |
| Codex provider | Installed app-server over stdio, configured home, correlated requests, scoped tools, notifications, stop | Missing CLI, login required, real fixture session or official test double, interrupt, malformed stream, exit, child-tree cleanup |
| Claude provider | JS SDK and separately installed CLI, conversation and permissions scope | Choose and measure a versioned bridge or supported native protocol. Preserve tool restrictions, stream, stop, instance settings and resume. |
| Pi provider | Installed RPC mode with explicit EVB extension and restrictive flags | Retain unpacked extension path, environment and startup acknowledgement. Refuse unexpected tool exposure. |
| Provider setup | Multiple named instances, model, supported effort/speed, paths, eligibility, secret storage | No scans of unrelated account stores, explicit reauthorization on incompatibility, no token in diagnostics or argv dumps |
| Panel | Conversation bound to a provider instance, open tab and document activation, retained across Save As, discarded on replacement/close/quit | Open two books, switch while streaming, use attachment and preset, stop, start new chat, verify late response isolation |

Before cutover exercise the actual installed client configuration. R14 used an ephemeral loopback fixture successfully with the old Linux packaged binary and the extracted proxy. Reproduce on Windows with spaces in the path. Keep the compatibility path narrow. Recognize only the expected legacy application invocation. Never turn the new executable into a general script runner. Remove only registrations known to be owned by EVB. A user-edited connection needs visible repair guidance. See [evb-mcp-proxy.mjs](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/scripts/evb-mcp-proxy.mjs), [codexMcpIntegration.ts](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/electron/features/agent/codexMcpIntegration.ts) and [evb-pi-mcp-extension.mjs](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/scripts/evb-pi-mcp-extension.mjs).

M23 has three additional controls.

- Select two instances of one driver in one tab. Reset only one chat and verify the other survives. Preserve [storageKeys.ts L1-L11](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/app/constants/storageKeys.ts#L1-L11) selection, legacy selection and model favorites from the renderer store or disclose a reset. EVB panel lifetime is separate from provider retention. Compare Claude chat and discovery, Codex start and resume, and Pi’s no-session invocation with test doubles. Make no promise of remote erasure.
- Allow the active turn to follow only its own accepted successor revision. Save then read again and inspect the output independently. Reject an unrelated change. A failed post-commit acknowledgement can coexist with committed bytes. See [agentWorkspaceBridge.test.ts L421-L497](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/unit/electron/agentWorkspaceBridge.test.ts#L421-L497).
- Use a fake clock and local send recorder. [settings.ts L96-L103](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/packages/contracts/settings.ts#L96-L103) defaults usage on, diagnostics unknown and both integrations off. With a fresh UTC period and eligible packaged runtime, observe a usage attempt at 60 seconds, then suppression after success. Compare opt-out under identical conditions. [usagePing.ts L84-L126](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/electron/features/usage/usagePing.ts#L84-L126) suppresses automation and CI, so a silent automation run cannot prove consent handling.

**Settled by AS5, confirmed by a spike in M23.** The Claude SDK is a real Node dependency. Try the supported native integration with equivalent semantics first, then an optional separately versioned, verified provider component. Prove clean-machine usability without assuming a global Node installation. Count its installed and download size, compatibility lifecycle and privacy cost. A hidden bundled Chromium fallback invalidates the full native target. An optional bridge cannot silently remove the feature from offline users who already configured it. Report the route that worked in the M27 packet.

### 12.2 Permission boundaries

- A window, menu invocation and agent request each provide a different context. Validate at OS input, protocol, storage, clipboard, network and provider trust boundaries. Internal typed state should not repeatedly reinterpret untrusted JSON. Distinguish reading, previewing, modifying, saving externally and initiating another application.
- Build tool descriptors and dispatch from one policy inventory. An embedded provider has a bounded surface and a scoped session. External MCP has a separate opted-in service. Assert denial for wrong session, expired token, changed revision, replaced document, wrong tab and a capability disabled by settings. Revalidate after asynchronous confirmation before applying an effect.
- Hold no cross-window ambient path privileges. Validate indirect DjVu component names, staged files, URI schemes and paths from file pickers or drag. Prevent path traversal and accidental alias writes using established grants and file identity checks. Exercise Unicode, case, links, short names and redirected folders. A desktop migration must not relax existing file policy.
- Isolate processing of untrusted files where practical. Keep a bounded count, byte cap and lifetime for all external messages, images, decompression, scratch and provider output. Use trusted libraries and existing controls for passwords, code signing and credential storage. Never export secrets to make profile migration convenient.
- Keep diagnostics and usage preferences distinct. Inspect [sentry.ts](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/electron/features/diagnostics/sentry.ts), [usagePing.ts](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/electron/features/usage/usagePing.ts) and [settingsDiagnosticsConsent.test.ts](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/unit/electron/settingsDiagnosticsConsent.test.ts). Match current defaults and consent transitions. Verify network activity before enablement, after disablement and on a fresh profile. Scrub paths, filenames, document and OCR text, typed queries, environment, provider payloads and tokens. Do not upload raw crash dumps containing document memory by default.
- Validate all old trust assumptions that previously depended on preload, IPC sender checks or an isolated renderer. Native shared memory and direct function calls do not remove the need for a caller identity. Require a bounded parser-failure and resource-exhaustion drill with approved fixtures before moving a worker into the main process.

## 13. Distribution, upgrade and return to a known-good build

### 13.1 Treat old installers as clients of the new build

Start with [electron-builder.yml](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/electron-builder.yml), [release-channels.md](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/docs/release-channels.md), [updates.ts L398-L412](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/electron/updates.ts#L398-L412), [updateHealthMarker.ts](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/electron/updateHealthMarker.ts), [release.yml](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/.github/workflows/release.yml), [store-appx.yml](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/.github/workflows/store-appx.yml) and [assert-windows-publisher.mjs](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/scripts/release/assert-windows-publisher.mjs). Preserve existing package identity and client behaviour while changing build technology. Separate the packaging proof from publication. Check license and attribution requirements against [LICENSE](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/LICENSE), [NOTICE](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/NOTICE) and [THIRD_PARTY_NOTICES.md](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/THIRD_PARTY_NOTICES.md) for the complete locked graph, including bundled fonts, precompiled shaders and native runtimes. The GPUI license does not automatically cover third-party widgets or assets. Release drills use isolated profiles, test channels and disposable identities where appropriate. Never point an experiment at a live feed. A Nightly published under D24 through `release.yml` is a release, not an experiment.

| Channel | Carry forward | Required evidence |
|---|---|---|
| Windows direct | Per-user non-one-click NSIS, custom install directory, x64 and ARM64 feed selection, shell registrations, job launcher, publisher policy | Install from current app, clean setup, update over a populated profile, nondefault directory, failed download, relaunch, Windows hold-open and uninstall |
| Microsoft Store | `EugeneBarsky.EVBViewer`, application `EVBViewer`, existing publisher and full-trust requirements | Identity, architecture, package validation, upgrade over Store-shaped state, file activation, no direct updater or manual track control |
| macOS direct | `com.evb.viewer`, Developer ID/team continuity, hardened runtime and helpers, signed update ZIP, DMG, notarization, stapling | Verify installed bundle, helper signatures, LaunchServices, quarantine launch, old-to-new and new-to-new update, interruption and retry |
| Linux | Existing package name, architecture and deb metadata, desktop and MIME installation, glibc 2.35 ceiling for current baseline | Dependency and symbol audit including GPU and portal libraries. Clean install, upgrade and removal on baseline systems. No implicit desktop self-updater. |
| Common delivery | Stable and Nightly eligibility, checksum inventory, manifest, provenance, release mirror, version monotonicity and withdrawal behaviour | Validate against the existing client's feed parser and an independent verifier. Prove a disabled or withdrawn release is not offered to a clean client. |

Legacy updates currently apply to packaged non-Store macOS ARM64 and standalone Windows x64/ARM64 outside automation. Switching to Nightly selects a preference and eligible releases. Installation is a separate action. A newer Stable may overtake it. Switching back while ahead cannot force downgrade. Respect the existing shared version and Nightly slot rules while other targets continue releasing.

The public Windows signing policy supports an unenrolled stage and an enrolled publisher. R14 saw empty certificate tables on the four sampled outer installers, which is a historical observation only. Determine actual configuration, signature status and pin at every trial. Never weaken verification or assume current enrollment. Preserve the old updater's expected filenames, metadata, publisher constraints and architecture. Independently verify native update trust, rollback prevention, interruption behaviour and clean failure on invalid metadata before enabling direct delivery.

**Successor updater.** At M09 exercise isolated package installation and launch on all three systems. Check Windows NSIS handoff, macOS bundle handoff and Linux deb replacement. Keep Store servicing separate. At M26 prove two successive updates and one recovery per direct lane. Reserve separate versions for private drills and never publish them. The proposed implementation uses a Rust selector against a private mirror, a separate Windows launcher and signed macOS helper. [updates.ts L229-L254](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/electron/updates.ts#L229-L254) ignores the automation feed override when packaged. The unpackaged [updates.ts L817-L842](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/electron/updates.ts#L817-L842) simulator cannot perform an install. Use a predecessor built against a nonproduction feed with the real installer, record the configuration delta and keep exact released-client delivery open until independently demonstrated through an authorized route. E155 covers the UI only. Never redirect a production user’s updater.

| Transition | Pilot action | Refusal and failure drill |
|---|---|---|
| Legacy to candidate | Preserve [updates.ts L490-L521](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/electron/updates.ts#L490-L521) architecture routing, `latest-win-{arch}.yml` and `latest-mac.yml`, version policy, sizes, SHA-512 and existing publisher checks. Observe the actual Electron updater and Mac ShipIt finish. | Wrong architecture, corrupt bytes, withdrawn version, interruption, concurrent launch and failed preservation must leave a usable owner. |
| Native to native on Windows | Stage outside the live install. Check trusted release metadata, version, digest and enrolled Authenticode publisher before handing off to the verified NSIS package. Exercise its actual silent upgrade arguments, target directory, wait, exit, reboot requirement and relaunch. | Reject a mismatched signer. An unenrolled channel needs independently authenticated release metadata and an approved trust path. A checksum supplied by the same untrusted source is insufficient. |
| Native to native on macOS | Use a separately signed, versioned helper outside the bundle being replaced. Verify archive provenance, extracted code identity, designated requirement, nested signatures and OS assessment. Stage on the destination volume, wait for the app to exit, use an authorized recoverable bundle swap and verify launch. | Test read-only DMG, protected Applications directory, declined elevation, quarantine, invalid team, partial swap and restart. Preserve OS security checks. The old Electron framework cannot be assumed present. |
| Native to recovery | Offer an authenticated higher-version package through the same supported selector, reopen an edited and a recoverable document and verify provider disablement. | Interrupt after each durable step. Prove the recovery helper or an independently installable repair can resume even when the new UI never starts. |

**M26 checks, 19 December 2026.** On Linux, the selector authenticated production metadata for 6/6 combinations of `v0.1.630` and `v0.1.630-nightly.20261219.2` with macOS ARM64 and Windows x64/ARM64. Both channel preferences selected Stable. The probe checked each tag separately and fetched no installer bytes.

Against `scripts/release/rehearsal/privateUpdateFeed.ts` (`b4f28f55a0`), 12/12 Rust selector invocations passed on Linux across the primary and mirror routes for unenrolled Windows x64 and ARM64. Each combination staged synthetic bytes, rechecked them and discarded the file and receipt on withdrawal. The Windows launcher passed 30 handoff tests with simulated platform calls. The initial cross-target Rust checks omitted native linking. Private receipts under `.devkit/gpui/M26/` include `production-metadata/`, `feed-interop/` and `windows-launcher/`.

**Windows handoff (`f95e4e9925`).** On Windows 11 x64, three Win32 tests covered process wait, image identity, sharing locks and refusal of unsigned files. WinVerifyTrust accepted a signed Node executable with its exact publisher and rejected mismatches. This checks the verifier with a known signer, leaving the enrolled installer path open. The x64 launcher linked at 3,803,648 bytes. The ARM64 link did not run because this guest lacks the Rust target and linker. The run finished with eight of nine phases passing (`.devkit/gpui/M26/windows-native-d25.log`).

**Nightly metadata (`e8eeeb2f81`).** The compiled predecessor accepted the other Windows architecture's installer when the entire metadata file was swapped, even with a matching digest. The final publication check accepted the same swap before the fix. It now requires the installer URL and legacy path to agree with the architecture and version of each Windows Nightly feed. All 12 checks passed, including both swap directions, a dry run and a Stable control. This covers producer routing. The predecessor was exercised through download with a simulated host, leaving installation and U3 open.

**M26 notices, 19 December 2026.** `desktop/scripts/notices.mjs` generated the same 751,346 bytes on macOS and Linux from the two pre-integration locks. The file covers 714 distinct registry packages, including all 517 normal and build dependencies in the ten sampled release trees across five targets. The check failed as expected when a shader credit was removed. This verifies the inventory before packaging. Recheck the merged lock, installed notices, runtime libraries and other bundled files against each final package. After M11, the merged locks and 22 toolbar icons produce 752,662 bytes (SHA-256 `c02a55fd6b46f546bb6f46af45573ef71356f1797a90e8f213ec3177ce85951a`). Both an altered icon and an extra icon failed verification.

**M26 admission, 19 December 2026.** The standalone app module passed 12 tests on macOS and 10 configuration assertions across five builds. These used a recording installer and disposable profiles. On 20 December, a Linux X11 real-input check used a disposable profile and an isolated debug build with a simulated direct channel, feed and recording installer. An unavailable Nightly kept the Stable offer, a refused restart preserved the exact note and source file, cancellation and a forwarded open each prevented handoff, and one explicit restart on an empty workspace released the installer once. The ordinary Linux build exposed no updater controls. The integrated M07 build passed 254 windowless macOS tests. These checks do not establish installed delivery. M14 and M23 must supply workspace and provider preservation.

**Private packages, 20 December 2026.** The Windows x64 NSIS at `16d892ab07` measured 21,096,422 bytes. The updater launcher accounted for 1,388,021 packed bytes and the notices for 70,787. Independent extractions agreed on all six payload hashes. The PE versions, both viewer and launcher build identities, feed length and SHA-512 matched. The installer was unsigned under the unenrolled policy. This was a package inspection only. The final size still depends on the integrated UI and updater.

The windowless macOS arm64 build at `d4f4bb806b` produced the viewer, engine, print helper and update helper. Both build reports matched the private feed, version and test team. The update helper reported handoff schema 1. This checks the payload before Developer ID signing, notarization and installation. Normal Nightly runs still build Electron.

**Nightly packaging.** On protected main, dispatch `release.yml` with `channel=nightly`, the current green `candidate_sha`, `dry_run=true` and `native_drill=true`. This selects the five native targets alone. Each runner stages three private versions under `0.0.1-nightly`, verifies the package against its own private feed, checks withdrawal and removes the packages. The rehearsal has no upload, Android signing, draft, mirror write or publication step. Package delivery alone does not prove the installed transitions in U3.

[The private delivery run](https://github.com/evb0110/evb-viewer/actions/runs/50579924757) at `10ab8789ee` passed on 20 December 2026. All three versions reached both routes on macOS arm64, Windows x64 and arm64, and Ubuntu 22.04 amd64 and arm64. The 27 package and metadata records matched their local sizes and SHA-256 digests. Each withdrawal stopped the selector. macOS used Developer ID and notarization. Both Windows jobs had no configured publisher or signing credentials and used the unenrolled policy. This run exercised no installed updater and published no release.

The reviewed `NIGHTLY_DESKTOP` setting in the workflow stays `electron` through M27. After D24 passes, changing it to `native` selects the same package builders with the production feed and the actual Nightly version. Stable and regular dry runs stay on Electron. Finalization accepts only the selected matrix with five distinct artifact IDs. It rechecks native installer and feed digests against the version and source commit, and still verifies the shared archive consumed by Android. Only final release files enter the existing checksums and attestation steps.

On Ubuntu 22.04 amd64 the private primary and mirror each delivered both native debs and the higher Electron repair. The three files matched independently pinned digests. Corrupt and truncated downloads failed, and inactive and withdrawn releases returned 503. The native binaries met the glibc 2.35 ceiling. The native deb uses its own maintainer scripts because the default post-install hook tried to change permissions on a missing Chromium sandbox. No desktop self-updater runs on Linux.

**Windows executable ownership.** [installer.nsh L4-L33](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/build/installer.nsh#L4-L33) checks the executable name, waits roughly 30 seconds on upgrade and aborts if still present. Test with a connected external stdio client, an idle worker, an active export and an unrelated same-name process. Prefer distinct helper names and an installed proxy outside the files being replaced. For a legacy launch using the app name, prove a compatible handoff and parent exit while preserving the caller’s pipe lifetime, or require an explicit reconnect and safe retry. A long-lived app-named proxy or multi-role executable must pass this drill. Check remaining file locks even with distinct names. Never bypass the running-app check or kill unrelated processes. If the lock persists, defer installation and leave the working version intact.

**Delivery checks at M26–M29.**

- U0 omits both install and uninstall hooks for the fixed [installer.nsh L35-L44](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/build/installer.nsh#L35-L44) Explorer Combine key. A separate executable name alone can still overwrite or remove the incumbent command. Verify ordered multi-select before, during and after preview. Include JP2 alongside PDF, DjVu and DJV in actual [electron-builder.yml L153-L165](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/electron-builder.yml#L153-L165) association launches where advertised. Opening through the picker is separate evidence.
- On a private Landing mirror follow the direct Stable download and the explicitly selected Nightly download. Verify architecture, filename, length and digest. Check the withdrawn or inactive case against [latest.get.ts L282-L311](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/landing/server/api/releases/latest.get.ts#L282-L311). [releaseRolloutPolicy.ts L42-L62](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/packages/release-selection/releaseRolloutPolicy.ts#L42-L62) withdraws tags. Treat all architectures on the affected tag as exposed unless a narrower stop is proved. Use a private approved-host trial. A percentage rollout cannot identify consenting volunteers. Test an already-downloaded package separately.
- Apply the existing enrolled or unenrolled Windows policy consistently to candidate and recovery. Preserve the enrolled publisher requirement and Stable-first enrollment. Require authenticated native update metadata and verification on both paths. Block a route lacking a supported trust mechanism. For draft 6 only the signing gates of `release.yml` were inspected (D24). Certificate enrollment and signature status were not.
- Compare actual Debian control versions with `dpkg --compare-versions`. The N9 control version reported in the later review uses `0.1.627~nightly.20261219.9`, which sorts below 0.1.627. A hyphen copied from the filename reverses that result. Rehearse in-place upgrade and forward repair on both architectures. Require versioned Store upgrade evidence separately from a clean AppX launch.

### 13.2 Migration sequence

| Transition | Preconditions | Pass evidence | Abort and recovery |
|---|---|---|---|
| U0 disposable preview | Unique identity, profile, scratch and updater-disabled mode. No OS association theft. | Side-by-side with BASE using separate test documents and OS accounts where needed | Remove preview alone. Production untouched. |
| U1 read-only compatibility | Authorized snapshot of old state while owner shut down. Include drafts, scan records, links, unsettled writes, protected notes, unknown and corrupt files. | Native explains every entry, lists exclusions, changes no profile, destination, stage or backup bytes | Old binary still opens the original store. Unsupported items explicitly identified. |
| U2 round-trip | Native writes a private clone in a backward-readable format, checks all references and exercises native edits | Old reader on a second clone recovers native changes and drafted work. Compare a fresh process in both directions. | Any destructive quarantine or unrecognized state blocks activation. Preserve both clones. |
| U3 installer rehearsal | Installed predecessor configured for nonproduction delivery, candidate and higher-version recovery. Record any difference from released client. | Old updater accepts candidate, closes only after preservation, starts candidate and confirms health. Candidate accepts the next update. A simulated prompt alone fails. Keep the exact predecessor check open until exercised. | Abort leaves a usable known-good install, unresolved writes and profile intact. |
| U4 bounded opt-in | Per-platform performance and compatibility gates, support procedure and rollback rehearsal | Volunteer cohort using verified installer, direct feedback plus consented aggregate indicators, no forced channel switch | Stop offering, preserve user files, release the tested forward recovery build if necessary. |
| U5 wider rollout | Evidence independently reviewed for platform, architecture and distribution route | Observe startup, failed upgrades, recoveries, file association and ordinary workflows through one subsequent update | Freeze only affected route when safe, never strand a user with no supported upgrade. |
| U6 retirement | Compatible readers and recovery path tested, old supported clients accounted for, remaining consumers audited | Explicit deletion inventory, stable successor, documented support and retained regression evidence | Delay removal of any required reader, bridge, test or update format. |

**U2 legacy control (`2cdafbf310`).** On Linux, `scripts/release/roundtrip/` ran the legacy writer and reader in `tests/fixtures/release/roundtrip/` on isolated synthetic profile copies. Eleven scenarios passed, including nine parent-verified process kills. Two controls correctly blocked activation for incompatible settings and an unresolved external reference. Windows 11 on NTFS reproduced all 11 successes, both refusals and nine process interruptions. The Windows unit suite passed five tests and skipped three POSIX-only cases. See `.devkit/gpui/M26/roundtrip/RESULTS.md` and `windows-native-d25.log` in its parent directory.

**U2 document store, M12 and M26.** Windowless macOS arm64 (`d4f4bb806b`) and Windows 11 x64 on NTFS (`b53d9d116c`) ran the same test-only M12 adapter against Electron persistence in fresh Node processes. On each system the legacy control and each direction passed 11 cases including nine parent-confirmed kills. Inspection left the clone unchanged. Recovery preserved the committed prefix, redo history, draft revision, Save As destination and displaced original. A second fresh reader saw the same state and changed no files. Newer settings and an unresolved reference blocked activation as expected. The adapter supplies fixture settings, recent files and checkpoints. Full startup, workspace restoration, M23 state and installed recovery remain open. See `scripts/release/roundtrip/README.md` and the private `report.json` receipts under `.devkit/gpui/M26/roundtrip/{mac-store-e,win-b53d9d}/`.

**U2 installed-profile path, 20 December 2026.** In a disposable profile on Linux X11, the direct build and Electron 44.9.1's single-instance API excluded each other, forwarded a file and reclaimed the profile after process death. This used an Electron test entry point. The native app found the old namespace, checked settings, recent files, checkpoints and referenced documents, and recorded readiness after session inspection. Tests interrupted activation at six steps. The receipt never exempts the next start from inspection.

The app writes `document-drafts` version 3 against the numeric working revision. Real input and two process kills recovered an open editor and then a committed note on page 6. The saved PDF held one copy. The Electron annotation store supplied a multilingual open editor and a highlight. Native restored both, continued the text and published exactly the two expected annotations. A fresh process running the predecessor's workspace and annotation modules replayed and recaptured all four snapshots. A dirty directory recorded before its tab reached the Electron layout reopened once as an editable draft and saved the continued text. Stale revision, unsupported metadata and a missing page left all store files byte-identical. This covers the two pilot commands only. Unsupported annotation, metadata or media plans block activation until the corresponding editor can replay and save them.

**U3 package-manager control.** An offline Ubuntu 22.04 amd64 container installed the private Electron predecessor, upgraded to two successive native packages and recovered with a higher Electron package. All four `0.0.1~nightly.20261220.N` control versions sorted in order and below Stable. Both Electron builds accepted the PDF and reached renderer readiness. Both native builds passed the installed view check, including five engine kills each. Before repair the native executable was made unlaunchable. The source and a synthetic profile witness survived every step and purge removed the registrations. Receipts, including the predecessor configuration changes, are in `.devkit/gpui/M26/packages/linux/`.

**U3 installed draft recovery, Ubuntu 22.04 amd64.** Two further offline runs used the native profile reader from [#2553](https://github.com/evb0110/evb-viewer/pull/2553). Real input created an open FreeText editor in installed Electron .1. After a forced stop, native .2 and .3 each resumed the same editor, took another edit and were killed with the source PDF unchanged. With .3 made unlaunchable, one run installed a verified native .4 and the other installed an independently pinned Electron .4. Native resumed the editor directly. Electron restored the exact unsaved text box and a double-click reopened it. Both accepted the last edit and saved once. Independent PDF readback before and after purging the package found a single note with the original ID and all three continuations. The logs in `.devkit/gpui/M26/installed/` cover these two repair paths for the pilot editor. Linux ARM64 and both in-app updater transitions still need installed proof.

### 13.3 Crash and rollback drill

1. Record the preflight identity, current version, channel, store format, free space and exclusive access. If migration cannot finish safely, offer a reversible exit. Do not require users to delete working data to upgrade.
2. Preserve originals under existing ownership. Write an idempotent migration intent, create candidate state, verify complete file references and witnesses, and select the new owner only after readiness. Recover after interruption at every step. Never allow two applications to independently write the same profile.
3. Validate profile import with dirty tabs, composition draft, scan review, pending and previously unsettled publication, duplicate file names, signed copy, incompatible newer settings, recent history, assistant disabled and configured, and a stale registration. Require exact behaviour on no-space, permissions and interrupted activation.
4. Preserve the old client health marker schema and suppress repeated failed attempts as documented in the code. BASE tracks three old-version startup failures and seven-day suppression. Marker creation belongs immediately before the actual install after successful preservation. A cancelled quit must not count as an installation attempt. This marker does not prove the new binary reached a usable page. Add a separate candidate health criterion using a successful launch, restored session inspection and clean subsequent start.
5. Check [installer.nsh](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/build/installer.nsh) hold-open behaviour and [checkMacShipItInstallInProgress.ts](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/electron/updates/checkMacShipItInstallInProgress.ts). A Windows update waits or aborts safely while the old process is still open. Mac relaunch must not race an active ShipIt operation. Validate the actual successor path even if its updater implementation changes.
6. Rehearse withdrawal before initial release. A feed stop protects users who have not updated. For users already on the new build, offer a compatible higher-version repair or fallback package using the established channel and identity. Rehearse offline repair from a trusted local package when the application cannot start. Store users receive a Store-compatible higher version and Linux users a valid package update.
7. A pre-migration backup alone is insufficient after a user creates new edits. Require forward recovery of every later revision, draft, media dependency, checkpoint and new destination. Until proven, restrict pilot writes to backwards-compatible state or a clearly isolated test workspace. Never restore an old user file over a newer one during rollback.
8. Preserve old readers and migration receipts until the support policy allows retirement. No time-based cleanup of user work. Collect only non-sensitive cohort signals. A reproducible data-loss, wrong-document, unauthorized service or unavailable recovery path immediately suspends expansion.

**M26 interruption checks.** The Linux health-store tests passed 36 cases. Across 11 runs, recovery advanced both records after 264 process kills, 132 during each record’s staged write (`.devkit/gpui/health-scratch/`). On macOS, 11 unit and 7 transaction tests passed with ad-hoc signatures. The copied helper recovered across six interruption points, including the gap between atomic exchange and journal update. The test supplied or withheld launch acknowledgement without opening an app (`.devkit/gpui/M26/macos-helper/`). Developer ID acceptance, ShipIt, LaunchServices and installed recovery remain unverified.

## 14. Stages

Every stage is **OPEN**. Work them as section 0.8 describes. "Done when" is the binding acceptance (W12). Lane names are those of section 0.7. The owner tags O1–O12 name the subsystem of section 3.2 that owns the state a stage introduces. They are not people.

### 14.1 Pilot · M00 to M10

#### M00. Land the ledger

**Needs.** Nothing.

**Build.**
- Commit this file as `docs/gpui-migration.md` and link it from `docs/README.md`. Add one line to the repository `AGENTS.md`: native desktop code lives in `desktop/` and follows `docs/gpui-migration.md`.
- Record the working base, the `main` commit you start from, in section 16. List the files that differ from BASE with `git diff --name-only 0d75f5d0235c <base>` and compare against the paths this ledger cites. For a cited file that changed, re-read it before relying on a line anchor. Do not repin the links. Treat each behaviour change in that diff as a change of section 14.4: assign it to the stage that owns its area (AS7). Re-measure the section 2.3 inventory and the section 6.3 size allowance against the working base.
- Run `fleet-host check` for `bgk`, `kubuntu` and `bgk-win11` and note which lanes of section 0.7 are reachable.

**Done when.** The ledger is on `main`. Section 16 names the working base, the reachable lanes and the owning stage of each BASE to working-base behaviour change.

**Leave out.** Reconstructing REL or N9 installers. Section 2 already holds what later stages need from them.

#### M01. Baseline numbers for the shipping app

**Needs.** M00. Runs beside M02.

**Goal.** One harness and one table of numbers for A, the Electron app built from the working base, so the native pilot can be compared in M07.

**Build.**
- A harness under `scripts/diagnostics/` that launches an application with a document, waits for the application's own "first correct page" signal, confirms it with a window capture compared against an engine render of that page, replays a fixed input script and samples process-tree memory. It takes the application under test as an argument, so M07 points it at the native binary.
- Cases: blank start (P01), Nöldeke open, scroll forward and back, zoom 100% to 210% to fit (P02), typeset and photo zoom and pan (P04), Eusebius DjVu jumps 1, 17, 80, 1 (P05). Fixtures are in appendix C.
- Metrics: time from process start to first correct page, longest blank or stale interval during the input script, process-tree memory at first content, at the busy peak and 45 seconds after the last input, and installer bytes of the current Stable release per platform from the release assets.
- Memory measure per system: summed private working set on Windows, `footprint` on macOS, summed PSS on Linux.

**Facts.** `diag:pdf-open`, `diag:pdf-navigation-blink-trace` and `diag:pdf-tabs` already drive the Electron app and report readiness and blank runs. Reuse their signals. The hidden-session launcher is `pnpm electron:run`.

**Done when.** Section 16 holds five warm runs per case, raw values and medians, for the macOS, Linux x64 and Windows 11 lanes. The harness is on `main`.

**Leave out.** ETW, WPR and Instruments tracing. The warm-pool, scratch and prepared-page counters of section 3.1, which serve candidate B (AS2). OS-cold reboots. 120 Hz measurement.

#### M02. Build graph and a first window

**Needs.** M00. Owner O10.

**Goal.** `desktop/` builds in release for five targets, opens a window everywhere, talks to the real engine once, and CI guards it.

**Build.**
- The workspace of D11 with `gpui = "=0.3.0"` and the platform crates, features recorded in section 17.
- `evb-viewer-next` opens one window, spawns `evb-engine run`, asks for the page count and page sizes of a file given on the command line and shows them as text. On Windows keep child processes in a Job Object so they die with the application. `evb-windows-job-launcher` exists for this.
- The `desktop_native` CI job and classifier rule of section 0.6, with a classifier test for a `desktop/`-only change and for a mixed change.
- A build report script that prints binary size, the duplicate dependency list and the runtime library dependencies per target.

**Facts.** Section 0.6. The local Mac has Rust 1.92.0 and 1.99.1 installed, so the first build downloads 1.100.0. The companion reader is pinned in `native/evb-engine/Cargo.toml` at `evb-pdf-rs` `c16c25359625` and is not a dependency of `desktop/`.

**Done when.**
- Release builds succeed in CI for Linux x64 and ARM64, macOS ARM64, Windows x64 and ARM64 from one committed lockfile.
- The window opens and shows the correct page count for the Nöldeke fixture on the macOS, Linux (X11 and Wayland), Windows 11 and Windows 10 clean lanes. The Windows 10 run uses a self-contained build with no developer runtime.
- Section 16 records binary size per target and confirms no reader, codec or OCR symbols are in the UI executable (D09).
- A `desktop/`-only pull request runs `desktop_native` and not the Electron lanes.

**Leave out.** Rendering pages. Packaging. Any change under `native/`.

#### M03. Toolkit gate

**Needs.** M02. Owners O7, O9, O10.

**Goal.** Prove on all three systems that GPUI 0.3.0 presents frames, takes real input, edits mixed-direction text and exposes controls to assistive technology. This is the cheapest point to learn that it cannot.

**Build.** A probe screen in `evb-viewer-next --probe` with an image that redraws on resize, a multiline text field built on GPUI's input handler ([example](https://github.com/zed-industries/gpui/blob/531fd5df2f7fb9c6f8406f885c5254dfa5755ba9/crates/gpui/examples/input.rs#L288-L390)), a button and a list. It logs backend, adapter, feature level and software or hardware status at start.

**Done when.**
- **Frames.** On every lane the default launch, with no environment overrides, presents new frames after resize and after a scale change. Logged backends: Metal on macOS, Direct3D on the Windows guests (software adapter expected there), and whatever wgpu selects on Linux. On Linux also launch under lavapipe and under llvmpipe. Section 4.2 has the source facts.
- **Recovery.** On `bgk-win11`, disconnect and reconnect RDP with the window open. Frames resume or the application shows a recovery message and keeps its state. A live process with a dead window fails.
- **Text.** The three vectors of section 8.2 (Arabic wrap order, pointed Syriac, Hebrew with digits and Latin) pass for caret movement, selection rectangles, pointer hit testing and copy. The D13 route that passed is recorded.
- **IME.** A Japanese composition commits once and cancels once through the Windows IME, macOS text services and IBus or Fcitx on BGK, driven by real OS input where the lane can automate it and by the GPUI test harness otherwise. Lanes that used the harness are listed in section 18.
- **Accessibility.** The field, button and list are readable with name, role and value through UI Automation, the macOS AX API and AT-SPI, queried from outside the process.
- **Floor.** The import audit of the Windows executable confirms AS8.

**Stop.** If a lane cannot present frames by default after one bounded fix, or no D13 route passes, that is the Q03 or Q06 kill criterion in section 15.4. Report with the evidence.

**Leave out.** Device-disable drills on real adapters, suspend and resume, monitor hot-plug, live screen-reader transcripts (section 18). Any PDF content.

#### M04. Engine view sessions

**Needs.** M03. Owners O3, O8.

**Goal.** `evb-engine view` serves revision-pinned tiles and viewer data for one document to the UI process, and the UI can cancel by killing it.

**Build.**
- In `native/evb-engine`: a `view` mode. Requests are JSON lines on stdin. Each reply is a JSON header line followed by exactly the number of payload bytes the header declares. Messages: open (source path, revision, authorized components), render (one-based page, matrix, width, height, slice with edits, request generation), read viewer data and slices, intern an appearance document by digest, release cached pages, close. Rendering calls the existing executor ([file_request.rs L151-L182](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/native/pdf-page-ops/src/file_request.rs#L151-L182)) with a sink that writes to the reply.
- In `desktop/`: the engine client (spawn, lines, frames, kill) and the session type that owns one view process per open document, checks each reply once (W2) and drops replies of an old generation.
- The four executor items of section 3.5 resolve as follows. Cancellation is a kill and reopen. Measure kill to next served tile. Add a between-strip cancel check in `pdf-page-ops` only if that time breaks zoom reversal. Cache lifetime is the process lifetime plus the release message. Large edits use interned appearance documents so the tile key stays under the 65,536-byte cap. Copies are counted once and left alone unless M07 shows them.

**Facts.** The executor has no cancel parameter. `tile_source()` defaults to absent, so supply a revision-fenced identity or expect no prepared-page reuse. The prepared page is one thread-local entry. Request limits are 32,768 pixels per side and 16,777,216 pixels. `run` and `serve` must not change.

**Done when.**
- Tiles from `view` are byte-identical to `evb-engine run` `renderPageTile` output for the section 2.4 pages and scales.
- The live-edit control of section 2.5 gives 4,096, 0 and 4,096 blue pixels through `view`.
- A truncated payload, an oversized declared length and a reply from an old generation are each rejected by the client without a crash.
- Kill during a render, then the next request, is served by a fresh process. The time is in section 16.
- The P07E boundary control: keys of 65,535 and 65,536 bytes reuse the prepared page, a key of 65,537 bytes does not, and the same large edit sent as an interned appearance document does.
- Closing a session leaves no engine process. `pnpm verify` and the native integration suites pass unchanged.

**Leave out.** Shared-memory slots. In-process linking (candidate D). Packed tile bytes unless a W10 spike shows the pipe copy matters. DjVu, which is M06.

#### M05. PDF viewport

**Needs.** M04. Owners O5, O7.

**Goal.** One window reads a PDF: single and continuous modes, fit, zoom, jump, rotate, with bounded memory.

**Build.** The viewport planner as a pure module (section 5.1), tile identity and the residency state machine (section 5.3), the reservation ledger with the first 2 GiB policy (section 5.5), presentation through GPUI images kept across paints. Record geometry goldens from `pdfViewportGeometry.ts` (W3). Pick the tile size with one W10 spike over 256, 508, 512 and 1024 on the Windows 11 and macOS lanes.

**Done when.**
- P02, P03 and P04 run through real input on each lane. Window captures at rest match engine renders of the same page, scale and rotation. No capture shows a page other than the target.
- The R01 visibility controls of section 5.1 reproduce the TypeScript goldens.
- Rows 1 and 2 of section 3.6 pass as tests.
- After ten open, jump, close cycles the reservation ledger returns to zero and process-tree memory grows by no more than 10% between cycle 3 and cycle 10 (G09).
- P07E, driven by injected edit snapshots, shows identical appearance before and after zoom.

**Leave out.** Facing mode, thumbnails, sidebar, search, selection. Display-list replay (D10). A second window.

#### M06. DjVu sessions

**Needs.** M04. Owners O5, O8.

**Goal.** The same window reads DjVu through `view` with rectangle requests and shared decodes.

**Build.** The stateful DjVu session of section 5.4 in `view`: open with an authorized component map, render a rectangle to RGBA with explicit format, release, close. The existing `DjvuRead` job stays as the full-page oracle.

**Facts.** At BASE `djvu_read.rs` opens the document per request, renders with `rect: None` and outputs PNG, PPM, PGM or PBM. The decoder accepts a rectangle lower down ([render.rs L467-L492](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/native/evb-djvu/src/render.rs#L467-L492)).

**Done when.**
- P05 and P06 pass on each lane. Composed rectangles equal the full-page oracle.
- Four concurrent rectangle requests for one page cause one decode.
- A missing, replaced or unauthorized sibling component is refused and leaves the open session usable.
- Text zones and the second-component bookmark of the appendix C fixtures resolve to the right page.

**Leave out.** DjVu conversion to PDF (M22). Search UI (M16).

#### M07. Pilot numbers

**Needs.** M01, M05, M06. Owner O6.

**Goal.** The same table as M01 for the native pilot, and the first reading of the targets.

**Build.** Point the M01 harness at `evb-viewer-next`. Add the two software-rendering lanes. Close a second probe window while the first idles and check that memory returns (the Windows teardown fact in section 4.2).

**Done when.**
- Section 16 holds the native numbers beside the baseline for every lane and case.
- Every metric that is worse than A by more than 10% on any lane has a named cause and either a fix or a line in section 17.
- G02, G03, G08 and G09 are evaluated on the Windows lanes and reported with the caveat that the guests are not the constrained PC.

**Leave out.** Attribution between transport and toolkit. Cold-boot studies. Tile size and policy sweeps, which M05 settled.

#### M08. Text, selection and one edit

**Needs.** M04, M05. Owners O9, O10.

**Goal.** A user selects pointed Syriac and mixed-direction text, copies it, highlights it, adds one FreeText note, saves to a copy and reopens it.

**Build.** The text inventory and selection geometry from engine data (section 8.1), the copy shortcut, one highlight and one FreeText edit with the D13 text route, undo and redo, and save of a copy through the existing `SaveMutations` job. The document tree for assistive technology covers the page text and the note.

**Done when.**
- The section 8.1 table rows for Syriac, `oﬃce`, `A😀`, `123 עולם abc` and vertical Japanese give the stated selections and copied strings on each lane.
- A highlight and a pointed-Syriac FreeText note survive save, reopen in the native app and readback by an independent PDF parser. The original file is byte-identical.
- An unsupported glyph is refused with the draft kept (section 8.2).
- Undo after save and redo after save produce the R09 behaviour of section 9.1.
- The note's text is reachable through the platform accessibility API.

**Leave out.** The other annotation tools, replies, the full save state machine (M12, M13, M17).

#### M09. Print, package and read-only profile

**Needs.** M04. Owners O10, O12.

**Goal.** Prove the three riskiest host services early: print, an installable package and reading an existing profile without changing it.

**Build.**
- Print one marked two-page document through D17 on each system, to a PDF or spool destination.
- A disposable package per system under the D12 identity, by the D18 route. Record which route worked.
- A read-only inspector that opens a synthetic profile shaped like a real one (section 10.1, U1) and lists every entry it understands and every one it does not.
- The feature-complete size worksheet of section 6.3, one line per increment with a measured or bounded value.

**Done when.**
- The printed output has both pages in order with the mark in place on each system.
- The package installs, launches and uninstalls on the macOS, Linux and Windows 10 clean lanes without touching an installed EVB Viewer (U0).
- The inspector changes no byte of the profile, the destination files or their backups.
- The worksheet total for the Windows x64 installer is in section 16 with its largest unknowns named.

**Leave out.** Signing, notarization, update feeds, Store packages (M26). Secret migration.

#### M10. Pilot checkpoint

**Needs.** M00–M09.

Evaluate these lines and post the packet (D22):

1. The pilot journey passes on the macOS, Linux X11, Linux Wayland, Windows 11 and Windows 10 clean lanes: open a PDF and a DjVu, read, jump, zoom, select and copy text, highlight, add a pointed-Syriac note, save a copy, reopen, print.
2. G08 holds on the pilot fixtures and G09 holds on every lane.
3. On every lane the native pilot is no worse than A by more than 10% in time to first correct page, settled reading memory and blank idle memory.
4. The size worksheet shows a path to G01, or names the component that prevents it.
5. Sections 17 and 18 are current.

The packet is one page: the section 16 table, the D13 and D18 routes that worked, patches carried against GPUI, lines of Rust added by area, and the section 18 list. All lines pass: continue with M11. Otherwise stop condition 6.

### 14.2 Feature completeness · M11 to M25

Before starting one of these stages, expand its row into the Goal, Build, Done when and Leave out form above as the first commit of the stage, using what the pilot taught. The row's "Done when" is the minimum.

| Stage and owner | Needs | Build | Done when |
|---|---|---|---|
| M11 · O1/O2 | M10 | Application bootstrap, OS activation queue, document grants, layout shell, the command model of section 7.2, localized design system and settings projections (D16) | Empty, loading, unavailable, dirty, modal and error states are reachable by keyboard on each lane. A09, A13 and A23 of appendix A pass. |
| M12 · O4 | M10 | The store of D14: witnesses, leases, append and replacement journals, signed and protected originals, refusal semantics | The S0–S6 interruption table of section 10.2 passes on copies. The old reader opens native-written copies. A20 and A21 pass. No write to a live profile. |
| M13 · O3/O9 | M10, M12 | Semantic history, pending edits, save frontier and revision binding (section 9.1) | S2a, ED06, the 128 and 129 command limits and the 32 MiB cost limit reproduce the TypeScript goldens. A19 and A27 pass. |
| M14 · O2/O4 | M11–M13 | Windows, panes, tabs, tab transfer, linked views, recent and open positions, crash checkpoints, claim and restore (section 7.1) | P08 and P11 pass. Rows 3, 6 and 7 of section 3.6 pass. Source and destination crashes during transfer leave one recoverable copy. A10, A11 and A26 pass. |
| M15 · O5/O7 | M10, M11 | Remaining viewing: facing mode, thumbnails, high zoom, page input, navigation refinements, GPU retirement across windows | P02–P07 viewing with the full shell loaded. The two and three window budgets of section 5.5. A02, A04, A06–A08, A15, A28 and A29 pass. |
| M16 · O9 | M13–M15 | Search and its index, word and multi-page selection, the text-review sidebar, the accessible document model (sections 8.1 and 8.3) | P06 and P07 search, P09 query and copy. E182 and E183. AT02 and AT03 through the platform APIs. A24 passes. |
| M17 · O3/O9 | M13–M16 | All annotation tools, styles, notes, image placement, comments and appearance projections | ED01–ED06 and ED08–ED10. INK1 and INK2 of appendix D3. P07E with real editor input. An independent reader shows each object once. A18 passes. |
| M18 · O3/O4 | M13–M17 | Page operations, labels, bookmarks, metadata, repair, combine, import, protected inputs and optimize (section 9.2) | ED07 and P09 rotation. Row 4 of section 3.6. The page-index control of section 9.2. Originals untouched on failure. A03 and A14 pass. |
| M19 · O6/O8 | M10, M12 | Job supervisor: attempts, limits across windows, progress, stop, checkpoints, crash recovery and cleanup (section 10.3) | A cancelled job leaves no owned child and no unowned scratch. A stale report from a cancelled attempt is ignored. The three shutdown clocks of section 10.3 fire as at BASE. |
| M20 · O8/O9 | M16, M18, M19 | OCR chooser, model delivery, language order, review, searchable PDF and structured DOCX (section 11.1) | `pnpm run test:ocr:quality:required` unchanged and green. The R15 structure control. Source preserved on cancel at each point of section 11.1 item 4. A05, A12 and A25 pass. |
| M21 · O3/O8 | M17–M19 | Scan cleanup detection, review, output and restored sessions (section 11.2) | SC01–SC10. The scan-cleanup oracle suites unchanged and green. A22 passes. |
| M22 · O8/O10 | M09, M14, M18, M19 | Print on all paths, region capture, image export, multipage TIFF and DjVu conversion (section 11.3) | P12 against a PDF or spool destination with every sheet checked. Exports decoded by an independent decoder. Row 5 of section 3.6. The Linux clipboard image fact of section 4.2. A01, A16 and A17 pass. |
| M23 · O11 | M11–M14, M19 | External MCP server, the legacy launcher invocation, provider selection, scoped tools and the assistant panel (section 12, AS5, D15) | The four opt-in combinations with process and loopback observations. A copied legacy stdio configuration works on a clean install. The three M23 controls of section 12.1 with test doubles. A late effect after the user switches documents is denied. Native secrets round-trip through the D15 store while `providers.json` stays byte-identical. No provider starts during ordinary reading. |
| M24 · O10 | M14–M23 | The platform matrix for every finished workflow: accessibility, IME, all nine locales, clipboard, menus, shell and permissions (sections 7.2, 7.3 and 8.3) | AT01–AT07 through the platform APIs on each lane. Longest labels fit at 100% and 200% scale. The macOS menu rebuild fact of section 4.2. |
| M25 · O1/O6 | M14–M24, M26 | Scheduling, profiling and leak work on the complete application | P01–P14 and P07E with the M01 harness. G01–G10 reported. Each target that needs section 18 hardware is listed there, not marked passed. |

### 14.3 Release preparation and owner gates · M26 to M31

| Stage and owner | Needs | Build | Done when or gate |
|---|---|---|---|
| M26 · O12 | M09, M12, M23 | Production-identity packages for every target (private rehearsals on disposable accounts, D12), release metadata, notices, the native updater of D18, the U2 round trip and the U3 installer rehearsal against a private mirror (section 13) | Everything that needs no signing identity passes on the fleet. A predecessor built against the private feed updates into the candidate, and the candidate into its successor. Row 9 of section 3.6 passes. Native packages are signed and notarized inside `release.yml` from its existing secrets (D24). Store validation is prepared and listed in section 18. Stop condition 1 applies to the Store and to any signing outside the hosted workflow. |
| M27 · O1/O12 | M24–M26 | Feature-complete private release candidate. Reconcile every command of appendix A and every scenario of appendix D with a native result or a recorded reason. | No unowned gap. Post the M27 packet: targets, the appendix D reconciliation, section 18 and the rollback rehearsal. Continue with M28. |
| M28 · O12 | M27 | **Nightly cutover, go-ahead given 19 December 2026 (D23, D24).** Cut a real Nightly through the existing Nightly path in which the native app replaces the Electron desktop build on macOS, Windows and Linux (U4 on the Nightly channel). The Nightly carries the production identity of D12 and continues the existing release line above the latest Electron version. | The Nightly is published. On each system an installed Electron Nightly updates into it and returns to a known-good build per section 13.3, through a real higher-version recovery. The D24 guardrail holds. Section 18 items 1–5 are waived here. |
| M29 · O12 | M28 | **Owner gate.** Stable, Store and wider rollout per platform and channel (U5), with old-to-native, native-to-native and native-to-recovery updates demonstrated. | The owner says go. |
| M30 · O1/O12 | M29 | **Owner gate.** Remove the Electron desktop host by the deletion manifest of section 15.3, after a consumer audit. | The owner says go. Web, extension, Android, release tooling and old-format import still build and pass. |
| M31 · O1 | M30 | Final reconciliation of targets, incidents, unrun items, the support floor and maintainer documentation | Sections 16–18 are final and the ledger is marked closed. |

### 14.4 Changes that land while this runs

Do not freeze the shipping product. When a change lands in the Electron app or the engine after the working base, decide which stage owns its area (AS7). If that stage is done, port the change before the next checkpoint. If the change touches a file this ledger cites, re-read the cited lines. Rebuild the M01 baseline when an engine, scheduler, model, codec or default changes, and keep the old numbers in section 16 marked as superseded.

**Recurring cost sample.** For the M10 and M27 packets, report how the following recent changes would have split between shared engine work, Vue work and native work. It is context for the owner, not a gate.

| Change | Files affected at BASE | What it shows |
|---|---|---|
| [#2501 rendering and scheduling](https://github.com/evb0110/evb-viewer/commit/922ce656227f7998c4ffa117bc3ed475fa021e07) | 9 app, 3 tests | Browser worker pooling stays in Vue. Page-detail and navigation policy would also need native tests. |
| [#2482 OCR worker budget](https://github.com/evb0110/evb-viewer/commit/0b8cf12385374322c61db7b2f5d0047d7347bc40) | 1 native | Single-source. |
| [#2478 search filtering](https://github.com/evb0110/evb-viewer/commit/fb1d7281a44d50767cf5b70b25e3521f4bf25be2) | 2 native | Engine filtering is shared. Result verification runs on both surfaces. |
| [#2462 saved-file fidelity](https://github.com/evb0110/evb-viewer/commit/5bcfb1802f10e74bfb0a34cf25b3ff5ab695c216) | 1 electron, 5 native, 2 tests | The host boundary, reopen checks and store compatibility need a native counterpart. |
| [#2431 compact page labels](https://github.com/evb0110/evb-viewer/commit/c88c042ffa2c3193a185ef23b96e563e877ab731) | 4 app, 1 native, 1 packages, 7 tests | Label editing and caret handling are written twice. Serialization is shared. |
| [#2429 assistant conversation ownership](https://github.com/evb0110/evb-viewer/commit/f49c6f033f776434870515940bab92c046b80905) | 2 app, 1 docs, 10 electron, 8 tests | Tab and session ownership and provider lifecycle are host work that the native app owns alone after M30. |

## 15. Verification, deletion and kill criteria

### 15.1 Evidence levels

| Level | Minimum proof | Cannot establish |
|---|---|---|
| V0 source | Immutable link, owner, caller and feature flag | That a user can invoke it |
| V1 controlled operation | Real operation on named bytes, observed output and a negative control | End-to-end UI correctness |
| V2 component | Application model and GPUI test harness with simulated inputs and deterministic scheduling | OS focus, IME, accessibility adapter or compositor |
| V3 real app | Installed or release-mode app in an isolated profile with real OS input, external inspection of results and clean shutdown | Every distributor's installer or physical hardware |
| V4 platform | Named physical device, driver, display and storage, OS reader, print or installer as applicable | Another OS, CPU or delivery route |
| V5 continuity | Upgrade from supported predecessor, use, subsequent upgrade, rehearsed recovery with later work intact | Future compatibility beyond the tested support policy |

The [GPUI test harness](https://github.com/zed-industries/gpui/blob/531fd5df2f7fb9c6f8406f885c5254dfa5755ba9/docs/src/concepts/testing.md) is a useful V2 layer. Native automation can use UI Automation, AX and AT-SPI where available plus OS input. A debug probe may observe a pending operation or resource count. It cannot invoke a private handler in place of the user gesture it claims to verify. Keep real-app runs hidden and non-disruptive where possible. Real presentation, screen reader, print dialog and RDP checks need dedicated interactive test hosts. A hidden offscreen window cannot provide physical refresh evidence.

### 15.2 Existing gate correspondence

Retain the existing jobs until a named successor proves every affected observable. The commands below are existing reference entry points from [package.json](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/package.json). They have not been run for this document. Apply repository and host scheduling rules, prerequisites and fixture access on the actual execution date. No new product command is implied.

| Existing entry point or policy | Keep or replace by observable | Candidate evidence |
|---|---|---|
| `pnpm verify` and selected fast tests | Keep for all retained TS/Vue, locales, tokens, contracts, architecture and release policy | Add Rust formatting, lint, lock and platform interface checks to candidate workspace with effective compiler pins |
| `pnpm run test:rust` and [Cargo.lock](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/native/Cargo.lock) | Preserve independent algorithm and codec assertions including current engine bindings | Same operations in the new consumer and production graph, no patch drift |
| `pnpm run test:integration:wasm` | Preserve shared engine ABI and browser behaviour | Match selected operations and readbacks, keep differing platform constraints explicit |
| `pnpm run test:ocr:quality:required` | Preserve languages, difficult cases and effective acceptance rules | Same model hashes, raw metrics by language plus saved-layer and export parity |
| `pnpm run test:scan-cleanup:affected-oracles` and `test:scan-cleanup:canonical-identity` | Retain affected validation plus full selected release corpus | Tone, placement, resolution, hidden OCR and page mapping checked from final bytes |
| `pnpm run test:e2e e2e-drawing` (one lane) and separate browser suites | Existing visible contracts remain evidence for Electron and shared clients | Map each scenario to Rust test, native input or package drill with the same end state |
| `diag:pdf-open`, `diag:pdf-navigation-blink-trace`, `diag:pdf-facing-continuous`, `diag:pdf-tabs` | Retain comparable control traces | Add external launch, OS disk, process-tree and presentation measures |
| [classify-changed-areas.mjs](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/scripts/ci/classify-changed-areas.mjs), [ci.yml](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/.github/workflows/ci.yml), [ci-nightly.yml](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/.github/workflows/ci-nightly.yml) | Verify candidate-only changes actually select required jobs and contribute to aggregate gates | Demonstrate classification with a representative patch per source area and negative control |
| [process-safety-platform.yml](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/.github/workflows/process-safety-platform.yml), [dependency-audit.yml](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/.github/workflows/dependency-audit.yml) | Preserve platform child cleanup and dependency governance | Process tree death, native runtime dependencies, SBOM, redistribution inventory and signed helper verification |
| [verifyPackagedCorePdfSmoke.ts](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/scripts/release/verifyPackagedCorePdfSmoke.ts), [verifyPackagedScanCleanup.ts](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/scripts/release/verifyPackagedScanCleanup.ts), [verify-macos-signature.sh](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/scripts/release/verify-macos-signature.sh) | Retain real packaged operations and platform identity | Replace Electron automation endpoints only after native equivalents pass on installed artifacts |

The [test-electron-e2e-headless.sh L49-L60](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/scripts/test-electron-e2e-headless.sh#L49-L60) runner requires a project. Repeat with the other selected [electron-e2e-lanes.mjs L584-L607](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/scripts/electron-e2e-lanes.mjs#L584-L607) lanes, recording selection and skips. Use the separate [package.json L71-L72](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/package.json#L71-L72) visible-window script on its eligible host. Reconcile collected scenarios at M27. For shared startup or Save changes keep the [README.md L47-L60](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/README.md#L47-L60) hosted reader route, including Firefox 115 ESR on older Windows and Safari 17.4 download-a-copy behaviour versus writable Chromium handles. No new native OS targets follow from this.

### 15.3 Deletion manifest

A reference to a directory indicates an audit boundary, never blanket permission to delete it. Check build-time consumers, tests, CI, packaging, docs and remaining clients by import graph and runtime exercises. Archive the last reference configuration needed to reproduce comparisons.

| Candidate for retirement | Earliest condition | Must remain available |
|---|---|---|
| Electron main, preload, BrowserWindow and IPC adapters | Every desktop feature, installed update and recovery path has a successor on all supported routes | Portable protocol meanings, legacy launcher, file policies, diagnostics consent and recovery readers |
| Chromium print window, PDF plugin and raster HTML | Driver matrix passes for ordinary and fallback paths | Native print preparation, macOS helper where used, print result and cancellation tests |
| Desktop WASM packaging and Node renderer shims | No desktop runtime, CLI, tests or building step needs those artifacts | WASM for web, extension and Android and the independently versioned companion controls |
| Desktop UI branches inside shared app | No remaining platform depends on the branch. A browser-only scenario passes independently. | Shared Vue views, OPFS, extension opening, Android bridge and touch UI |
| Electron-only automation | Every user outcome has a retained named assertion with comparable fixture and failure sensitivity | Real files, capture methodology, legacy interoperability, comparison dataset and independent oracles |
| Electron updater and builder | Old clients can consume successor releases. Channel-compliant final and recovery packages pass U3–U5. | Channel policy, package identity, predecessor metadata, Store route, latest mirror and withdrawal support |
| JS assistant bridge | Supported alternative passes provider fidelity and installed client compatibility | Optional opt-ins, exact tool boundaries and user settings |
| Old manifest readers | Explicit end of supported recovery window plus verified import route for outstanding work | Access to all retained user work. No automatic destructive schema reset. |

Before M30 remove two concrete import dependencies or retain their owners. [scan.ts L1-L13](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/scripts/scan.ts#L1-L13) uses the desktop engine for the scan conversion and corpus tooling. Run both entry points against the replacement and compare saved output. [setupDesktopWasmPins.ts L1-L21](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/setupDesktopWasmPins.ts#L1-L21) imports the desktop manifest in shared [vitest.shared.config.ts L257-L261](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/vitest.shared.config.ts#L257-L261) setup. Verify browser integration and WASM artifact identity without the retired module before deleting it.

### 15.4 Kill criteria

When the evidence in the middle column appears, do what the right column says and record it in section 17. Stop for the owner only where section 0.2 says so. Q03 and Q06 are the M03 stop conditions.

| Question | Evidence that would change the decision | Disposition if confirmed |
|---|---|---|
| Q01 Is transfer actually expensive during real book reading? | Most frames use an efficient display list, stage I/O is cached, or B captures the benefit | Recompute the business case around size and baseline costs. Stop claiming transport dominates. |
| Q02 Is 50 MB feasible at feature parity? | Duplicated engine symbols, font packs or required provider runtime exceed the budget | Evaluate one worker binary and lazy optional component delivery, disclose total and reset target only by decision. |
| Q03 Does GPUI support the full desktop matrix? | Unsupported Windows graphics or input, failed Metal or AppKit interaction, unusable X11 or Wayland path, inaccessible critical controls on any OS | Test a bounded backend change or F. Preserve the support floor on every platform. |
| Q04 Is a smaller process tree hiding a larger commitment? | Private working set shrinks while commit, GPU shared use or hard faults rise | Fail the low-memory claim. Revise cache/worker architecture and retest. |
| Q05 Does direct linking reduce safety? | Worker failure now terminates all windows or blocks recovery | Prefer isolation. Require recovery drill and resource controls. |
| Q06 Are semantic edits actually portable? | Wrong bidirectional selection, inaccessible text, loss of previously supported FreeText or silent rejection, lost object IDs, broken reading order | Block expansion into general editing until the minimal mixed-script transaction passes. |
| Q07 Can users go back after doing new work? | Legacy app quarantines native data or misses a new draft, protected original or unsettled publish | Stop activation, retain backward writes or deliver a forward recovery reader. |
| Q08 What is the real cost of split frontends? | A representative semantic change requires independent policy decisions in Vue and GPUI | Move the shared rule only with two real consumers and preserved output tests. Estimate continuing duplication. |
| Q09 Are native controls actually easier for the target reader? | Users fail ordinary open, page jump, mark, save, print or recovery without expert help | Observe task completion on representative machines. Improve the workflow before broad rollout. |
| Q10 Would choosing a different toolkit remove the specific blocker? | Same engine and workload show materially better device support or text/AT in a second bounded screen | Reconsider GPUI using the same comparison protocol. No speculative restart of the whole product. |
| Q11 Is the baseline already broken? | The pinned incumbent fails the same case under identical inputs | Record incumbent defect separately. Preserve the stronger safety criterion and show both results. |
| Q12 Have we made evidence easier to pass? | Missing fixture, looser threshold, removed external parser, lost real-input assertion or hidden test skip | Reinstate the observable or record an explicit unresolved gap. No green status from absent coverage. |

### 15.5 Evidence record

One line in section 16 per check: stage, check or case ID, lane and host, candidate commit, fixture ID, the result with its numbers and the evidence path under `.devkit/gpui/<stage>/`. Record a failed or unrun check as plainly as a passed one. A check that could not run on the fleet goes to section 18.

Classify a failure before deciding what to do with it. **Critical** is lost work, a wrong-document action, a security fault or a silent publication error. The stage stays open until it is fixed. **High** is a supported lane failing to launch, a broken common workflow, materially worse quality, an unavailable fallback, an inaccessible critical control or repeated resource collapse. Fix it before the stage closes. **Medium** is a narrower failure or a missed performance target. Fix it, or log the cause and the stage that will fix it in section 17. A missing benchmark is a reason to withhold a performance claim. It is not evidence that the framework is slow.

## 16. Scoreboard

Fill this in as stages close. One line per check, with numbers. Raw evidence stays in `.devkit/gpui/<stage>/`.

**Working base.** `main` at [093a7b76b8](https://github.com/evb0110/evb-viewer/tree/093a7b76b8bf4d25c6cf3b40efb16eb1b1d79853) (merge of #2511), recorded 19 December 2026. Behaviour that lands on `main` after it goes through section 14.4. Links in this ledger stay pinned to BASE.

**BASE to working base.** `git diff --name-only 0d75f5d0235c 093a7b76b8` lists 93 files from nine merged pull requests (#2503–#2511). The ledger cites the same nine of them as in the header, and no other cited path changed. Line anchors re-read on the working base: the rectangle check behind [render.rs L467-L492](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/native/evb-djvu/src/render.rs#L467-L492) and the L467-L583 range is unchanged in substance and now starts at `pub fn render` on L956, below the new downscaling paths of #2507. [README.md L47-L60](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/README.md#L47-L60) is unchanged. `pdfViewportGeometry.ts` changed twice (#2509, #2511), so M05 records its W3 goldens from the working base. `ocrLanguages.ts`, `nativeResourceManifest.ts` and `generateElectronBuilderResources.ts` no longer mark or package bundled models (#2508).

| Behaviour change since BASE | Area | Owning stage |
|---|---|---|
| [#2508](https://github.com/evb0110/evb-viewer/pull/2508) Every OCR language model, English and Russian included, is an opt-in verified download. Installers ship none. | OCR chooser and model delivery | M20. The package and size consequence (no `resources/tesseract/`) is priced in the M09 worksheet and M26 packages. |
| [#2507](https://github.com/evb0110/evb-viewer/pull/2507) `evb-djvu` composites compound MRC pages and large colour IW44 pages directly at target resolution | DjVu codec, shared through `evb-engine` | M06. Arrives with the engine. The M01 baseline and the M06 full-page oracle both use the working-base engine. |
| [#2507](https://github.com/evb0110/evb-viewer/pull/2507) In-flight renders of pages outside the resident set are aborted after a jump or settle, also with no scroll direction | Page-source render queue | M06 |
| [#2509](https://github.com/evb0110/evb-viewer/pull/2509) PDF page dividers scale with zoom, and the pointer anchor stays steady during resize and pinch preview | Viewport geometry | M05 |
| [#2511](https://github.com/evb0110/evb-viewer/pull/2511) The scaled divider stays above a start-aligned page at opening and in single-page navigation | Viewport geometry | M05 |
| [#2516](https://github.com/evb0110/evb-viewer/pull/2516) The page shadow's offset and blur scale with the committed page scale, after pinch release and at first paint, as the gap does. Merged after the working base, routed in M03 under section 14.4. It changes no file this ledger cites. | Page presentation | M05 |
| [#2510](https://github.com/evb0110/evb-viewer/pull/2510) Command-wheel zoom steps faster | Zoom input | M05 |
| [#2510](https://github.com/evb0110/evb-viewer/pull/2510) Zoom to a dragged rectangle, from a gesture and a zoom-menu entry, with new strings in the nine locales | Viewing command | M15, and a new row for the appendix A reconciliation at M27 |
| [#2506](https://github.com/evb0110/evb-viewer/pull/2506) Scan cleanup keeps the provisional page size portrait for spreads and no longer panics on a rival frame | `scan-job` engine, shared | M21. Arrives with the engine. The scan-cleanup oracles cover it. |
| [#2528](https://github.com/evb0110/evb-viewer/pull/2528) Optimized JB2 and IW44 decoding | Shared DjVu engine | M06. Rebuild the P05 references and repeat the bundled and indirect controls. |
| [#2529](https://github.com/evb0110/evb-viewer/pull/2529) Workspace, toolbar, settings and menu changes | Shell and commands | M11 and M24. Preserve narrow-window undo and comment access, search focus (M16), page labels (M18), OCR page and language selection (M20) and scan cleanup (M21). Reconcile the changed appendix D journeys at M27. |
| [#2530](https://github.com/evb0110/evb-viewer/pull/2530) JPEG and JPEG 2000 decoding | Shared PDF engine | M05 and M07 use a rebuilt engine and refresh the comparison against Electron. |

The system requirements in the updated README are unchanged. The affected appendix D tests now reach commands through the revised toolbar, page controls and language picker. The original source links stay pinned. Section 16 retains the earlier observations.

No stage, because they do not change desktop behaviour: #2503 and #2504 (chunking and prefetch of hosted web builds only), #2505 (Nightly release tooling), the browser DjVu worker pool and worker-side WebP previews of #2507 (web and Android only), and the release, CI, landing-page and test files of #2508. Evidence: `.devkit/gpui/M00/`.

**Reachable lanes on 19 December 2026.** `fleet-host check` passed for `bgk`, `kubuntu` (through the relay) and `bgk-win11`. `bgk-win11` was shut down and was woken through `bgk-windows-control` first. Reachable lanes of section 0.7: macOS Apple Silicon (the Mac workstation), Linux x64 X11 and Wayland (BGK), Linux x64 second machine (Kubuntu), Linux software rendering (on BGK), Windows 11 x64 (`bgk-win11`), and hosted ARM64 (the v0.1.629 release run packaged on `windows-11-arm` and `ubuntu-22.04-arm` the same day). Not checked in M00: `bgk-win10` (first needed in M02) and the VPS.

| Stage | State | Pull requests | Result |
|---|---|---|---|
| M00 | DONE | [#2513](https://github.com/evb0110/evb-viewer/pull/2513) | Ledger on `main`. Working base `093a7b76b8`. Eight behaviour changes routed: M05 ×3, M06 ×2, M15, M20, M21. Five lanes reachable plus hosted ARM64. Installer re-measured below. |
| M01 | DONE | [#2519](https://github.com/evb0110/evb-viewer/pull/2519) | Harness `pnpm diag:desktop-baseline` on `main`. Five warm runs per case after one discarded warm-up on macOS arm64, Linux x64 (BGK, X11) and Windows 11 x64 (`bgk-win11`): 60 counted launches, no failures, every page capture confirmed against the engine render. Full per-case tables with every metric: `.devkit/gpui/M01/<lane>/summary.md`. |
| M02 | DONE | [#2515](https://github.com/evb0110/evb-viewer/pull/2515), [#2517](https://github.com/evb0110/evb-viewer/pull/2517) | Release builds pass in CI for all five targets from one lockfile (Rust 1.100.0, `gpui` 0.3.0). Stripped `evb-viewer-next` bytes: Linux x64 24,587,752, Linux ARM64 21,876,328, macOS ARM64 7,230,640, Windows x64 11,127,296, Windows ARM64 9,778,688. Duplicate packages 41 on Linux, 16 on macOS, 10 on Windows. Runtime libraries are system ones only: libc, libm, libgcc_s, libxcb, libxkbcommon and libxkbcommon-x11 on Linux, with Wayland, Vulkan and fonts loaded at run time; 18 system frameworks and dylibs on macOS; 26 system DLLs and no `VCRUNTIME140.dll` on Windows. D09 holds on every target: no PDF or DjVu reader, document codec or OCR crate is linked, and no such crate path is in the binary. The window shows the Nöldeke fixture's 4 pages and their sizes on macOS 27 arm64 (hidden, non-activating launch), Linux x64 X11 and native Wayland (BGK), Windows 11 x64 (`bgk-win11`) and Windows 10 22H2 x64 clean (`bgk-win10`, Cyrillic profile, no Visual C++ runtime installed). In every run the engine went through the job launcher on Windows, closing the window exited 0, and no engine process was left. #2517 changed only `desktop/` and `docs/`, and its CI ran `desktop_native` and Publication Policy alone. |
| M03 | DONE | [#2518](https://github.com/evb0110/evb-viewer/pull/2518), [#2524](https://github.com/evb0110/evb-viewer/pull/2524) | **Frames.** The default launch drew new frames after a resize and after a scale change on every lane: macOS 27 arm64, Metal on the Apple M3 Pro, hidden on a virtual display (scale 2 to 1); BGK Linux x64, KDE Plasma 6.6, X11 and Wayland, wgpu Vulkan on the AMD Radeon 680M (RADV, hardware; output scale 2 to 1.5); lavapipe (Vulkan) and llvmpipe (GL), both software, under environment overrides on both display servers; Kubuntu Dell X11, wgpu Vulkan on Intel UHD (CometLake GT2), resize only; Windows 11 (`bgk-win11`), Direct3D 11.1 on the Microsoft Basic Render Driver (WARP), scale 1 to 1.5 to 1 across RDP; Windows 10 22H2 clean (`bgk-win10`, Cyrillic profile, no Visual C++ runtime), the same adapter and feature level, new frames after a resize, no application error. **Recovery.** On `bgk-win11` the probe kept its state and drew new frames through an RDP sign-in at 150% that took over the console session, a disconnect, a reconnect at 100% and the return to the console. **Text.** D13: route 3's line layout over GPUI shaping (section 17). With real input on macOS, Linux X11 and Wayland, and Windows 11: Arabic wraps in logical order at 200 and 240 px; 59 to 60 caret stops per pass, monotonic on every line; 48 of 48 pointer hits land on the clicked boundary; a five-cluster selection copies `هذا ن`; pointed Syriac `ܫܠܳܡܳܐ` stops only at its four grapheme boundaries; a selection from Syriac into Hebrew splits into two highlight spans and copies `, Hebrew ע`; paste and undo restore the text; clipboard read outside the process on Linux (Klipper) and Windows (`Get-Clipboard`). No glyph fell outside its cluster in any logged layout. The platform shaping test passes in CI on all five targets, DirectWrite included. **IME.** A Japanese composition (`にほんご` to `日本語`) commits once as one edit and undo step, and a second one cancels with Escape and leaves the text unchanged, with real keystrokes through the Microsoft IME (Windows 11) and Fcitx5 with Mozc on X11 (XIM) and Wayland (text-input-v3). macOS used the GPUI test harness (section 18). **Accessibility.** Read from outside the process: AT-SPI (entry, text through the Text interface), the macOS AX API (`AXTextArea` value) and UI Automation (Edit with Value and Text patterns); both buttons and the list items by name and role, selection state included; activating a list item through each API runs the normal command. **Floor.** The CI-built Windows x64 executable imports from 26 system DLLs with no delay loads; the newest static imports are `GetDpiForWindow` and `GetSystemMetricsForDpi` (1607) and `icuuc.dll` (1703), and run-time lookups have fallbacks. GPUI requires `IDXGIFactory6` (1803), so AS8 holds. |
| M04 | DONE | [#2521](https://github.com/evb0110/evb-viewer/pull/2521), [#2522](https://github.com/evb0110/evb-viewer/pull/2522) | Every M04 check passes. `evb-engine view` tiles are byte-identical to `run` `renderPageTile` for all 21 rectangles of section 2.4. The section 2.5 live-edit control gives 4,096, 0 and 4,096 blue pixels through `view`, and the input is unchanged. P07E: keys of 65,535 and 65,536 bytes reuse the prepared page, 65,537 does not. A FreeText appearance over 64 KiB encoded is not reused inline, is reused when interned, and paints the same pixels. The client rejects a truncated payload, a declared length the reply cannot have and a reply from an old generation, each without a crash, in unit tests, and drops the old generation from a real engine on every lane. Kill during a render, then the next request, is served by a fresh process on macOS arm64, Linux x64 (BGK) and Windows 11 x64 (`bgk-win11`, through the job launcher): 5 of 5 runs each, times below. Closing the session left no engine process on any lane (Windows: no `evb-engine.exe` or launcher afterwards, six distinct engine PIDs, never two at once). `pnpm run test:rust` (2,758 tests) and `lint:rust` pass. `run` and `serve` are unchanged. Evidence: `.devkit/gpui/M04/`. |
| M05 | DONE | [#2535](https://github.com/evb0110/evb-viewer/pull/2535) | BGK X11 and Wayland each passed 21 real-input comparisons across P02, P03 and P04, and Windows 11 passed all 21 (11, 4 and 6). No capture showed another page. The P02 wheel gesture reached 215.5% against the 210% target. Every G09 close returned CPU and GPU reservations and leases to zero: 20 on Linux and 35 on Windows. From close 3 to close 10, process-tree PSS grew 0.11% on X11 and 0.77% on Wayland. The Windows working set has no trend, only a four-cycle trim (section 17). P07E: the X11 edit matched across all 1,811,520 overlapping pixels after a wheel zoom to 195.8% and back. Scripted 100% → 210% → 100% controls on X11 and Wayland matched the same pixels and showed the 18,030 edited ones. G08: every P03 window pixel equals the engine's tiles. The remaining delta against a one-request render is the engine's sampling phase, not ink loss (section 17). Tile size stays 512 after the Linux and Windows spikes. In the shared viewport on X11, 11 DjVu captures after real keyboard input matched all 24,644,362 compared page pixels, and ten DjVu cycles drained every reservation. On BGK X11 with no input, 16 idle launches (valid and corrupt DjVu and PDF, four each) showed the page or the error in the first presented frames once `29382ad8c1` resolved initial PDF opens before the window, as DjVu already did. macOS window lanes are at the M10 milestone (D27, section 18 item 11). Evidence in `.devkit/gpui/M05/`. |
| M06 | DONE | [#2525](https://github.com/evb0110/evb-viewer/pull/2525), [#2527](https://github.com/evb0110/evb-viewer/pull/2527) | P05 and P06 pass through `evb-viewer-next --djvu-check` on macOS arm64 (headless, no window), BGK Linux x64 and Windows 11 x64. Every composed page equals the `djvu-read` render at the same size and rotation. Jumps 1→17→80→1 cost one decode per new page and none on the return. 80 thumbnails peak at 19,184,400 retained bytes, and `release` leaves one conversion. No engine process is left. In the engine, four rectangles of one page cost one decode. The window lists a DjVu document read through `view` (BGK Wayland capture). |
| M07 | DONE | [#2534](https://github.com/evb0110/evb-viewer/pull/2534) | The M01 harness drives `evb-viewer-next` on every lane (`--app evb-viewer-next --binary`, `--paired`, `--renderer default|lavapipe|llvmpipe`, `--teardown`). Linux X11, five pairs against one engine: native is ahead of Electron on every time and memory metric, P02 first correct page 214 against 1,337 ms, settled 178.8 against 438.8 MiB, blank idle 80.0 against 371.7 MiB, P05 slowest jump 83 against 145 ms. One metric is worse: P02 blank only, 34 ms against 0, routed to M15 (section 17). Wayland, lavapipe and llvmpipe pass one smoke each. The Windows smoke of the CI x64 executable presents through D3D11 on WARP and passes; G02 9.7 MiB and G03 71.8 MiB on the guest, which is not the constrained PC. G08: no wrong-page frame in any page check. G09 on Windows: no growth over three series, after the growth rule moved to medians (section 17). Second-window teardown: memory returns on Windows; on X11 a bounded 8.2 MiB of heap stays. macOS at M10 (D27). Evidence in `.devkit/gpui/M07/`. |
| M08 | DONE | [#2539](https://github.com/evb0110/evb-viewer/pull/2539) | Linux x64 passed the five section 8.1 text cases with real pointer and keyboard input on X11 and Wayland. Each run checked 11 fresh selections against the system clipboard and painted rectangles, six retained selections after rotation and five page strings through AT-SPI. Each backend saved and reopened five copies in sequence (both edits, undo, redo, remove both, restore both). An independent PDF reader found the expected annotation IDs, highlight quad, note text and appearances. The source stayed byte-identical. An unsupported glyph left the exact draft editable. A new process exposed the saved note through AT-SPI on X11. Evidence in `.devkit/gpui/M08/`. |
| M09 | DONE | [#2531](https://github.com/evb0110/evb-viewer/pull/2531), merge `585e3b4c76` | **Print.** One marked two-page A4 fixture (`desktop/tests/fixtures/print/`) went through D17 on each system. Every output has both pages in order and the mark in place on each, checked on the rendered output by colour position: macOS 27 arm64 through the Swift helper (`--save-to`, PDFKit to a file, A4, no panel); Linux x64 (BGK) through CUPS to a disposable IPP spool queue (Letter), the print portal with the GTK backend (A4, confirmed) and the KDE backend (Letter, delivered, unconfirmed because KDE inverts its reply), both dialogs accepted through AT-SPI, and the CUPS fallback with no portal; Windows 11 (`bgk-win11`) and the installed copy on Windows 10 clean (`bgk-win10`) as engine raster at 180 DPI into GDI on Microsoft Print to PDF (Letter, A4). **Package.** The D18 route works as is: `electron-builder --prepackaged` over the native app directory (`desktop/scripts/package.mjs`) gives NSIS per user, DMG and update ZIP, and deb under D12. The Windows and Linux packages were unsigned. The macOS bundle was ad hoc signed and not notarized. Sizes below. Windows 10 clean, beside Stable 0.1.630: silent install, window shown, print, silent uninstall; Stable's 58 installed files, its 161-file profile, `HKCU\Software\Classes`, the `.pdf` choice and the shortcuts are identical before, during and after, and only Next's own uninstall entry comes and goes. Linux, beside an installed EVB Viewer 0.1.459 on BGK (window on X11) and on Kubuntu 24.04 (window under Xvfb with lavapipe): `apt` install, `dpkg --verify` clean, and its `/opt` tree, desktop file, AppArmor profile, `/usr/bin` alternative and MIME defaults identical after purge. macOS, beside EVB Viewer 0.1.630: DMG install and uninstall with the bundle tree, default handlers and LaunchServices records identical; the installed bundle ran only window-free (print to file, inspector), see section 18 item 11. **Profile.** The synthetic profile written by the real store code gave 62 understood and 7 unknown entries in standalone macOS and Linux `--inspect-profile` runs. The Windows 11 copy under a Cyrillic path and the installed macOS bundle each reported 61 understood and 7 unknown. The Windows copy omitted the synthetic `SingletonLock`. Before and after snapshots matched for the profile, destinations and backups on macOS and Linux (BGK), and for the copied profile tree on Windows 11. **Size.** Windows x64 21,028,440 bytes measured, 27.1 MB expected and 72.2 MB upper bound feature-complete (worksheet below). Evidence: `.devkit/gpui/M09/`. |
| M10 | OPEN | | |
| M11 | DONE | [#2540](https://github.com/evb0110/evb-viewer/pull/2540) | Linux x64 X11 passed A09, A13 and A23 on `b13a25fadd` with real input. F11, Escape and system controls restored the original frame and focus. The desktop entry and native picker opened files. Cancelling the picker or a delayed open and rejecting a damaged file kept the current document. A ready file opened past a stalled one, then the stalled one appeared once. The missing second DjVu page retained its number. Changing language and theme over a draft and cancelling a dirty close kept its exact clipboard text. Explicit discard closed only the selected document. The locale survived restart. 129 Linux tests passed, two ignored. No macOS window or Windows run at this stage under D27. |
| M12 | ACTIVE | | **Store.** `desktop/src/store/` implements D14: manifest version 1 decoded as `isManifest` accepts it, with unknown fields kept; `content-v2` witnesses that match goldens recorded from `contentWitness.ts`, and `file-v2` facts equal to Node's `stat` (checked on every hosted target where Node runs); revision files, appends, drafts, undo and redo; the three recovery steps of `open`; the Save transaction S0–S6 with pending-publish records, displaced and kept originals, exchange in place (`renameat2`, `renamex_np`) or rename aside, and the Windows replacement journal with its recovery; destination locks and read leases that defer S6; the signed-original record and its refusals; and a guard that refuses to open a store inside a live profile. **Interruption table.** Every row of section 10.2 passes on copies; the crash rows use real kills, a child test process stopped at a named point and killed (13 kills per run). Before S2 and while writing (append, rewrite, manifest temp): the original is unchanged, the prior revision reopens, partial bytes are cut. Candidate staged, intent recorded, check passed: only the recorded staging copy goes, a foreign file with a staging name stays, the destination is untouched, nothing retries. Replacement done, acknowledgement lost (exchange, rename sequence, before acknowledgement): settled clean, no second publish. Original moved aside: put back. External writer racing the replacement: its bytes kept as "(original)" and reported. Edit B after A: A on disk, B dirty, A+B saved once. Journal power loss: the destination is restored from the backup before anything trusts its absence. Unreadable volume: the record and the changes stay, then settle after it returns. **A20, A21.** A changed file refuses Save, keeps its bytes and the edit, and Save As still works. Save As refuses the protected original under any spelling (path, `.` component, case, hard link), reserved and relative targets, before any effect. A plain Save of a protected document asks for Save As, and Save As elsewhere clears the protection. **Old reader.** `desktop/scripts/old-reader-check.mjs` opened five native copies with the TypeScript store and the Electron desktop publication (saved, dirty append with history, drafts, an unacknowledged publish it settled, a signed-original record), saved the dirty ones, and the native store reopened every result. **Live profile.** Every check writes under the session temp folder; `Store::open` refuses the user-data, app-state and legacy temp folders of an installed app. Mac (arm64, APFS), windowless; hosted CI runs the same tests on Linux and Windows. Evidence: `.devkit/gpui/M12/`. |
| M13 | DONE | [#2544](https://github.com/evb0110/evb-viewer/pull/2544) | **Goldens.** `desktop/src/history/goldens/` holds 30 scenarios and the traces the TypeScript `useWorkspaceCommandLedger`, `AnnotationStore`, `usePdfAppAnnotationHistory` and `buildSerializationPlan` wrote for them; the Rust ledger and store reproduce every step. Ledger: 128 commands all kept and 129 retire the oldest with one disposal, costs of exactly 32 MiB kept and 32 MiB + 1 byte retiring the oldest, the newest kept alone above budget, alternating sources, redo, a redo tail disposed once, and pruning during a pending inverse. Store: ED06 (create then delete before the first save writes nothing, an edit to a saved note writes once and a repeated save writes nothing, undo after a save deletes the object or writes the inverse, redo recreates a transient bound to its new reference) and S2a (a refused publication after the working commit keeps the edit unsaved and Save As adds nothing; a stale revision never acknowledges). A mutation of the depth limit fails the comparison. **App.** Save, Save As and the editor's history run on the semantic history and publish through the M12 store (A19, A20, A21, A27). The real-engine process test saves edit, undo, redo, clear and restore, each a prefix extension of the previous file, then Save in place, A20 (external change refused, outside bytes kept) and Save As of the working revision; pypdf reads every output back. BGK X11 real-app lane with real input (M08's lane plus M13 steps): Save As through the GTK portal picker, then undo, redo, clear and restore each saved in place with Ctrl+S (every save a prefix extension of the last), exact AT-SPI note text and pypdf readback after each, A21 cancel keeps the edit, A20 refuses Ctrl+S after another program changed the file and keeps its bytes, the view then shows the working revision, and Save As publishes that revision; the opened file stays byte-identical and one store directory is left in the lane's private profile. Windows 11 (`bgk-win11`), the app's save path with the real engine: while a second process holds the destination without delete sharing (read, then read-write), Save is refused (os error 32), the file keeps its bytes, nothing stays beside it and the edit stays open; after release one Save publishes. The three pilot process tests pass there too. Evidence: `.devkit/gpui/M13/`. |
| M14 | DONE | `f8f2189b5d` | Linux x64 X11, real input on disposable profiles. P08 and section 3.6 row 3: linked views stayed on pages 8 and 2 alongside a different book. The moved tab kept its note. Undo returned in 0.57 s during a five-second Save in the other window. Both views kept the newer edit dirty and shared the new reader. An independent PDF reader found just the frozen note and, after closing the source and saving the undo, no note. Row 6: a stop after each of the destination, source and commit checkpoints restored one tab with its exact draft. A denied destination write rolled back. Row 7: shared-raster tests retire one subscriber without cancelling the other, cancel once on the last departure and separate revisions, transforms and edit payloads. P11: stops before and after replacement followed by a file association recovered the focused draft in the second tab, published exactly once and did not loop. A10, A11 and A26 passed with zoom, branching, a second tab and the preserved sidebar query. A PDF opened first at page 5, then at remembered page 9, then at recovered page 7 and at page 3 after replacement, without changing the file. Evidence in `.devkit/gpui/M14/verification/`. |
| M15–M18 | OPEN | | |
| M19 | DONE | [#2536](https://github.com/evb0110/evb-viewer/pull/2536) | `evb-viewer-next --job-check` against the real engine on the Nöldeke fixture (macOS arm64, windowless, three runs): the four-page print raster completes and its output outlives the attempt; a cancel after the first page leaves no engine process and no scratch, 0.66 ms from the request to `Cancelled`; an engine killed from outside fails its attempt with `exited`, keeps one checkpoint slot, and a retry resumes it and completes; a graceful quit with a job running finishes before the BASE 23 s clock, keeps the slot, and the next session resumes it. 19 supervisor unit checks with real child processes and the three clocks at 1/100 scale; 16 parallel runs of all 52 desktop tests green. Evidence: `.devkit/gpui/M19/`. |
| M20–M25 | OPEN | | |
| M26 | ACTIVE | [#2545](https://github.com/evb0110/evb-viewer/pull/2545), [#2546](https://github.com/evb0110/evb-viewer/pull/2546), [#2548](https://github.com/evb0110/evb-viewer/pull/2548), [#2549](https://github.com/evb0110/evb-viewer/pull/2549), [#2553](https://github.com/evb0110/evb-viewer/pull/2553) | Private delivery passed for three versions on all five targets. Linux amd64 installed draft recovery with both native and Electron repairs, M12 bidirectional store tests on macOS arm64 and Windows x64, and Linux profile exclusion and pilot v3 replay passed (section 13). The app holds restart until the workspace is idle. Full U2 coverage, M23, installed U3 and recovery on each lane, and section 3.6 row 9 remain open. |
| M27 | OPEN | | |
| M28 | OPEN | | The release workflow has a native package path. Public Nightly remains on Electron. After M27 and D24, promote EVB Viewer under D12 and verify recovery through a strictly higher Nightly. |
| M29–M31 | OPEN | | |

**Numbers.** Five warm runs per cell, median first, raw values in parentheses. The original M01 rows below are historical. The codec and workspace changes through #2530 supersede these Electron measurements for pilot comparisons. Use paired builds with the same engine for the next verdict.

| Case | Lane | Metric | A, Electron | Native | Note |
|---|---|---|---|---|---|
| Installer | Windows x64 | Download bytes | 150,694,647 (N9, section 2.3) | | G01 is 50,000,000 |
| Installer | Windows x64 | Download bytes | 137,560,711 (Stable 0.1.629 at the working base, section 2.3, M00) | 21,028,440 (M09 NSIS, D12, unsigned) | G01 allowance after engine and outer overhead 33,436,283 at M00, 33,286,817 at M09 (worksheet below) |
| Installer | macOS arm64 | Download bytes | 144,189,142 (Stable 0.1.629 `arm64.dmg`, M01) | 22,385,751 (M09 DMG; update ZIP 22,286,164) | Ad hoc signed, not notarized |
| Installer | Linux x64 | Download bytes | 110,047,876 (Stable 0.1.629 `amd64.deb`, M01) | 25,595,772 (M09 deb) | Built on Ubuntu 24.04, `libc6 (>= 2.39)` |
| P01 blank start | macOS arm64 | Idle memory at 45 s | 173.1 MiB (171.7, 172.4, 174.2, 173.1, 175.7) | M10, hosted macOS (D27) | Summed `footprint` |
| P01 blank start | Linux x64 | Idle memory at 45 s | 380.5 MiB (382.2, 381.5, 377.3, 380.3, 380.5) | 80.0 MiB (79.1, 79.8, 80.0, 80.4, 80.8) | Summed PSS. M07 paired A 371.7 MiB (370.0, 371.8, 371.9, 366.0, 371.7), X11 |
| P01 blank start | Windows 11 x64 | Idle memory at 45 s | 125.9 MiB (114.4, 127.0, 125.9, 125.9, 126.3) | 9.7 MiB (one run) | Summed private working set, private commit 188.8 MiB. G02 is 80 MiB for the native app. One D27 smoke run on `bgk-win11`, D3D11 on WARP, private commit 19.8 MiB |
| P02 Nöldeke | macOS arm64 | Process start to first correct page | 805 ms (805, 829, 805, 773, 780) | M10, hosted macOS (D27) | |
| P02 Nöldeke | Linux x64 | Process start to first correct page | 1,364 ms (1,529, 1,364, 1,517, 1,253, 1,244) | 214 ms (230, 214, 213, 219, 198) | M07 paired A 1,337 ms (1,272, 1,659, 1,298, 1,351, 1,337), X11 |
| P02 Nöldeke | Windows 11 x64 | Process start to first correct page | 1,539 ms (1,666, 1,539, 1,493, 1,665, 1,398) | 546 ms (one run) | One D27 smoke run on `bgk-win11`, D3D11 on WARP |
| P02 Nöldeke | macOS arm64 | Settled memory at 45 s | 426.0 MiB (426.0, 424.5, 424.9, 436.5, 426.3) | M10, hosted macOS (D27) | Summed `footprint` |
| P02 Nöldeke | Linux x64 | Settled memory at 45 s | 446.2 MiB (444.8, 446.2, 446.6, 447.2, 446.1) | 178.8 MiB (178.3, 178.8, 184.1, 178.4, 183.0) | Summed PSS. M07 paired A 438.8 MiB (434.1, 455.4, 438.0, 442.0, 438.8) |
| P02 Nöldeke | Windows 11 x64 | Settled memory at 45 s | 192.4 MiB (193.6, 192.3, 190.9, 192.9, 192.4) | 71.8 MiB (one run) | Summed private working set, private commit 258.3 MiB. G03 applies to the constrained PC. One D27 smoke run on `bgk-win11`, D3D11 on WARP, private commit 89.2 MiB |
| P02 Nöldeke | macOS arm64 | Longest blank or stale interval | 0 ms (0, 0, 0, 0, 0) | M10, hosted macOS (D27) | |
| P02 Nöldeke | Linux x64 | Longest blank or stale interval | 0 ms (0, 0, 0, 0, 0) | 68 ms (70, 69, 67, 68, 67) | M07 paired A 83 ms (85, 82, 83, 83, 84): the M07 reader counts Electron's stretched older raster as stale, the M01 reader did not. Blank only, stale excluded: native 34 ms (34, 35, 34, 34, 34), A 0 (section 17) |
| P02 Nöldeke | Windows 11 x64 | Longest blank or stale interval | 0 ms (0, 0, 0, 0, 0) | 49 ms (one run) | One D27 smoke run on `bgk-win11`, D3D11 on WARP. Blank only 32 ms |
| P04 typeset and photo | macOS arm64 | Longest blank or stale interval | 0 ms (0, 0, 0, 0, 0) | M10, hosted macOS (D27) | |
| P04 typeset and photo | Linux x64 | Longest blank or stale interval | 0 ms (0, 0, 0, 0, 0) | 621 ms (584, 621, 634, 601, 634) | M07 paired A 785 ms (792, 785, 785, 818, 785), M07 reader. Blank only 0 for both |
| P04 typeset and photo | Windows 11 x64 | Longest blank or stale interval | 0 ms (0, 0, 0, 0, 0) | M10, M25 (D27) |  |
| P05 Eusebius DjVu | macOS arm64 | Jump to correct page | 124 ms (138, 123, 124, 123, 139) | M10, hosted macOS (D27) | Slowest of the jumps to 17, 80 and 1 in each run |
| P05 Eusebius DjVu | Linux x64 | Jump to correct page | 150 ms (158, 151, 150, 150, 150) | 83 ms (87, 77, 83, 83, 78) | Slowest of the jumps to 17, 80 and 1 in each run. M07 paired A 145 ms (145, 142, 144, 155, 152). Blank only: native 53 ms, A 117 ms |
| P05 Eusebius DjVu | Windows 11 x64 | Jump to correct page | 150 ms (296, 148, 185, 143, 150) | M10, M25 (D27) | Slowest of the jumps to 17, 80 and 1 in each run |
| Second-window teardown | Linux x64 X11 | Kept after the last close, of the last open's increase | not applicable | 99.6% (8.2 MiB), growth cycles 3–10 0.16% | Section 4.2 check. Bounded and reused by the next open (section 17) |
| Second-window teardown | Linux x64 Wayland | Kept after the last close, of the last open's increase | not applicable | 45.1% (3.9 MiB), growth 0.04% | |
| Second-window teardown | Windows 11 x64 | Kept after the last close, of the last open's increase | not applicable | below the idle start (−156%) | D3D11 on WARP. Memory returns |
| G09 cycles | Windows 11 x64 | Quiescent growth, cycles 3 to 10 | not applicable | −0.40%, −0.17%, −0.72% (three series, medians of cycles 2–4 and 8–10) | Single samples at cycles 3 and 10 read 11.5%, 12.1% and 11.4%: a 4 MiB dip at cycles 3 and 7 in every series (section 17) |
| P02 Nöldeke | Linux x64 Wayland | First correct page, settled memory, blank only | not applicable | 274 ms, 175.9 MiB, 20 ms (one run) | Indicative (D27). Vulkan on RADV |
| P02 Nöldeke | Linux x64 X11 lavapipe | First correct page, settled memory, blank only | not applicable | 474 ms, 322.9 MiB, 35 ms (one run) | Indicative (D27). Vulkan on lavapipe, software |
| P02 Nöldeke | Linux x64 X11 llvmpipe | First correct page, settled memory, blank only | not applicable | 426 ms, 289.6 MiB, 38 ms (one run) | Indicative (D27). GL on llvmpipe, software |
| P05 Eusebius DjVu | Linux x64, three backends | Slowest jump to correct page | not applicable | Wayland 79 ms, lavapipe 111 ms, llvmpipe 101 ms (one run each) | Indicative (D27). Every jump matched |
| M04 kill during a render | macOS arm64 | Kill to next served tile | not applicable | 11.98 ms (12.38, 11.57, 11.58, 12.04, 11.98) | The killed engine is gone after 1.25 ms (median). A 4096×4096 tile at 4× is killed 10 ms in, and the next request is a 512×512 tile of page 2 from a fresh process. The warm 4096×4096 tile takes 39.1 ms |
| M04 kill during a render | Linux x64 (BGK) | Kill to next served tile | not applicable | 22.07 ms (25.35, 22.42, 22.07, 21.17, 21.71) | Gone after 1.66 ms. Warm 4096×4096 tile 179.4 ms |
| M04 kill during a render | Windows 11 x64 | Kill to next served tile | not applicable | 51.48 ms (48.86, 50.61, 55.96, 53.84, 51.48) | Through `evb-windows-job-launcher`. Gone, meaning the launcher exited after its job was empty, after 11.64 ms. Warm 4096×4096 tile 69.4 ms |

**M01 refresh after #2528, superseded by #2529 and #2530.** Linux x64 X11 at `5346f240ca`. Each case used a fresh warm-up and five counted launches. All 24 launches and 36 capture checks passed. The 10 reference images had the original hashes. These unpaired medians do not isolate the effect of a decoder. Evidence in `.devkit/gpui/M01-2528/`.

| Case | Metric | Electron median and warm runs |
|---|---|---|
| P01 | Idle PSS at 45 s, MiB | 385.8 (385.2, 385.8, 386.7, 383.7, 386.6) |
| P02 | Process start to first correct page, ms | 1440 (1756, 1307, 1440, 1272, 1508) |
| P02 | Settled PSS at 45 s, MiB | 451.0 (453.2, 449.5, 440.7, 451.0, 465.0) |
| P02 and P04 | Longest sampled blank or stale interval per case, ms | 0 (0, 0, 0, 0, 0) each |
| P05 | Slowest correct jump, ms | 155 (157, 152, 151, 156, 155) |
| P05 | Longest sampled blank or stale interval, ms | 131 (133, 131, 134, 130, 131) |

**Feature-complete size worksheet, M09.** Windows x64 direct download, decimal bytes as packed in the NSIS payload (LZMA2 with a 1 MiB dictionary and BCJ, one block per file, `app-64.7z` inside the installer). Price of the preferred layout E (section 6.3). Reconcile at M14, M19, M23 and M26.

| Increment | Measured at M09 | Expected | Upper bound | Basis | Owner |
|---|---|---|---|---|---|
| Installer wrapper: NSIS stub, plugins, uninstaller, payload header | 686,294 | 686,294 | 686,294 | Installer 21,028,440 less the packed files | M26 |
| Engine, one executable for job and view processes | 16,026,889 | 16,026,889 | 16,828,233 | Packed `evb-engine.exe` with `view` (15,884,913 at M00); upper allows 5% for later engine work | M12–M22 |
| Job launcher and app-local `vcruntime140.dll` | 142,464 | 142,464 | 142,464 | 90,662 and 51,802 packed | M02 |
| UI process at M09 | 4,172,793 | 4,172,793 | 4,172,793 | Packed `evb-viewer-next.exe`: GPUI and its platform crates, accesskit, the FreeText faces, view sessions, print, inspector | M02–M09 |
| Feature UI | 0 | 5,640,000 | 48,350,000 | 304,104 effective TS and Vue lines in `app/` and `electron/`, ported at 0.5 (expected) or 1.0 (upper) Rust lines each, less 5,519 ported. Expected at 38.5 packed bytes per line: the inspector, 116,208 bytes for 1,520 lines on macOS arm64, times the 1.68 Windows to macOS growth ratio of M02 to M09 and the 0.300 pack ratio of the UI executable. Upper at 161.9, the M02 to M09 Windows marginal, first use of GPUI subsystems included | M11–M24 |
| Locales, nine (D16) | 0 | 150,000 | 213,832 | Upper: `packages/i18n-app/messages` sources compressed (1,368,576 bytes raw) | M11 |
| Icons (D16) | 0 | 10,370 | 20,000 | The 120 Phosphor and 9 flag icons the app uses, 44,544 bytes raw | M11 |
| Offline OCR defaults | 0 | 0 | 0 | No model ships (#2508). Optional downloads, unchanged from Electron: 38 models, 324,735,942 bytes; English 9,556,501, Russian 9,430,988 | M20 |
| Notices for the native graph | 0 | 60,000 | 150,000 | Estimate for the license texts of the locked Cargo graphs; `THIRD_PARTY_NOTICES.md` today is 14,508 bytes, 5,324 compressed | M26 |
| Updater and network | 0 | 150,000 | 1,500,000 | Expected: WinHTTP and WinTrust through `windows-sys`, with `sha2` and `serde_json` already linked. Upper: a portable rustls stack | M26 |
| Authenticode signatures | 0 | 50,000 | 100,000 | Signed executables, installer and uninstaller | M26 |
| Optional providers | 0 | 0 | unknown | No Node or SDK ships (AS5). A Claude bridge, if section 12.1 needs one, is an optional download outside the installer | M23 |
| **Total** | **21,028,440** | **27,088,810** | **72,163,616** | G01 is 50,000,000 | |

Largest unknowns, in order: the feature UI (5.6 to 48.4 MB, the line count and the bytes per line both unmeasured beyond M09), the updater's TLS stack (0.15 to 1.5 MB), engine growth in M12–M22, and the size of an optional provider bridge. The G01 allowance after the engine and the wrapper is 33,286,817 bytes, of which the UI, launcher and runtime use 4,315,257.

## 17. Decisions log

Newest last. One or two lines each: date, stage, what was decided, the number or evidence behind it.

- 2026-12-19 · draft 5 · Sections 0.3 and 0.4 settle the items draft 4 left open (D08–D23) and state the defaults the owner can veto (AS1–AS8).
- 2026-12-19 · draft 6 · Owner decisions: the finish line is a real Nightly cutover after M27 (M28), Nightly releases are pre-authorized at any stage, section 18 items 1–5 are waived for Nightly, and Stable, Store, web, extension and Android stay as they are (D23, D24). Orchestrator's decision: the D24 guardrail on when a Nightly may carry the native app, one release in flight at a time. Signing for Nightly runs inside `release.yml` from repository secrets, checked against `main` `0a89e75d07`, so item 6 is narrowed to the Store.
- 2026-12-19 · M00 · Working base `093a7b76b8`, the `main` head at the start of M00. Its 93 changed files since BASE carry eight behaviour changes, routed in section 16 to M05 (3), M06 (2), M15, M20 and M21. Web-only, release-tooling and test-only changes get no stage. The installer was measured from Stable 0.1.629, whose tag is the working base itself: 137,560,711 bytes, 13,133,936 fewer than N9, almost all of it the removed models. The G01 allowance after the engine and outer overhead rises from 20,265,333 (N9) to 33,436,283. `bgk-win11` was shut down and was woken to check its lane.
- 2026-12-19 · M01 · Harness: `pnpm diag:desktop-baseline` (`scripts/diagnostics/desktopBaseline.ts`) takes the app under test as `--app`. The Electron driver `desktopBaselineElectronApp.ts` is the one part M07 replaces. Process start is the OS creation time of the app's main process. The first correct page is the renderer's own `evb:first-page-painted` mark, confirmed by a window capture whose luma correlates with the engine's `image-export` render of the same page region (pass at 0.75 and 0.1 above each neighbouring page). Every A capture beat its neighbours by at least 0.89.
- 2026-12-19 · M01 · The renderer marks no first page for DjVu, so P05 open time stays missing rather than filled from a harness poll (section 6.2). P05 reports the slowest of its three jumps per run, from the go-to-page command to the first frame in which the target page fills the viewport with committed content.
- 2026-12-19 · M01 · Inputs: scroll, modifier-wheel zoom and pan are CDP wheel events. Zoom steps, fit width and page jumps call the workspace commands the existing diagnostics drive. P01 leaves out the menu, because a hidden session cannot open a native menu without focus. The P04 zoom modifier follows the platform (Meta with the 2.5 gain on macOS, Control elsewhere), so the same four notches end at 743% on macOS and 284% on Linux and Windows. Each lane is compared with itself in M07.
- 2026-12-19 · M01 · Blank or stale means a visible page without the viewer's rendered canvas (PDF) or fresh source image (DjVu), sampled every frame. A preview-only canvas or an older image counts as stale. Memory is the whole tree under the main process: summed `footprint`, PSS or private working set, at first content, the busy peak (sampled every 250 ms during the script) and 45 s after the last input.
- 2026-12-19 · M01 · On `bgk-win11` a settled hidden window paints only on damage, so `Page.captureScreenshot` after a P05 jump can wait for a frame that never comes. The harness keeps a renderer frame stream open around each capture (`startRendererFrameStream`, as the session recorder does) and bounds it at 15 s, and the memory sampler and blank/stale trace pause around it. Every run counts busy samples, trace samples and jump timings inside capture windows, and all were zero. A/B, P05 only: on `bgk-win11` the unfixed harness hung in 2 of 4 launches (stopped at the second hang, D25) and the fixed one hung in 0 of 20 with 0 capture timeouts, same build. Fixed P05 on hidden macOS and on BGK X11: 0 failures in 21 launches each. The P05 rows above come from that fixed harness. P01–P04 on Windows come from the frame-stream revision before the pause, and on macOS and Linux from the revision before the frame stream. Neither change touches those cases' timed intervals, because their only capture precedes the script. One Windows P04 launch took 10.3 s to its first page against 1.5 s for the others, kept as a raw value. The Mac ran beside other agents' work, and each run records the load average.
- 2026-12-19 · M01 · The `pnpm electron:run screenshot` path (`page.screenshot` in `createCommandHandler.ts`) did not hang after a jump and settle on hidden macOS or BGK X11 (12 of 12 each), so it is unchanged. It was not tested on Windows (D25). The note for future hidden-window captures is in `docs/visual-review.md`. The reference render runs `evb-engine run` directly, found by the resolver in `scripts/lib/ocrLanguageBenchmarkEngine.ts`, keeping `scripts/` out of `electron/` internals.

- 2026-12-19 · M02 · GPUI features. `gpui` =0.3.0 keeps its defaults (`font-kit`, `wayland`, `x11`, `windows-manifest`). `gpui_platform` =0.3.0 adds `font-kit`, `x11` and `wayland`. Without `font-kit`, macOS falls back to GPUI's no-op text system and draws no text. Not used: `inspector`, `screen-capture`, `test-support`, `runtime_shaders`. No vendored patch. One API difference from the examples: `open_window` returns a `Task`.
- 2026-12-19 · M02 · Cargo runs from `desktop/`, locally and in CI (`working-directory: desktop`). rustup and Cargo find `rust-toolchain.toml` and `.cargo/config.toml` from the working directory, not from `--manifest-path`. From the repository root, the 1.92.0 root toolchain would build GPUI and fail.
- 2026-12-19 · M02 · D09 boundary. GPUI itself links the `image` crate with its general raster formats (PNG, JPEG through `zune-jpeg`, GIF, WebP, TIFF, and others) and `resvg` for UI assets: 11 such crates on macOS. They decode no document. D09 is read as excluding PDF and DjVu readers, EVB document codecs (DjVu, JBIG2, JPEG 2000) and OCR. `desktop/scripts/build-report.mjs` enforces that in CI against the linked package graph and the binary's crate paths, and the same scan finds `lopdf`, `hayro`, `djvu`, `jbig2` and `evb_ocr` in `evb-engine`. Dropping GPUI's image formats would need a D08 patch, and no M02 check needs it.
- 2026-12-19 · M02 · Engine client. `evb-engine` is found next to the executable, with no configuration. One request line goes to `evb-engine run`, and the reply is checked once at the pipe (W2): page count matches the pages, page numbers are sequential, sizes are finite and positive, and a reply line is capped at 64 MiB. On Windows the engine runs under the existing `evb-windows-job-launcher` binary, which owns the Job Object. The UI keeps the server end of the launcher's control pipe, and closing it, including by the UI dying, kills the job. No second Job Object code path was written.
- 2026-12-19 · M02 · Windows runtime. `evb-viewer-next.exe` links the CRT statically (`desktop/.cargo/config.toml`) and imports only system DLLs. `icuuc.dll` is Windows' own ICU, present from 1703, below the AS8 floor. `evb-engine.exe` and the launcher still import `VCRUNTIME140.dll`, as shipped today. The clean Windows 10 run carried an app-local `vcruntime140.dll`, the way packaging's `bundleWindowsMsvcRuntime` does. `native/` was not changed.
- 2026-12-19 · M02 · macOS hidden launch. GPUI sets the Regular activation policy for windowed apps, which overrides `LSUIElement`. The lane therefore launched without activation through `cua-driver launch_app` (focus stayed with the previous app) and moved the window to a virtual display before capturing it. `evb-viewer-next` does not call `activate`.
- 2026-12-19 · M04 · View protocol. A request is one externally tagged JSON line: `{"open":{…}}`, `{"render":{…}}`, `{"read":{…}}`, `{"intern":{…}}`, `"release"`, `"close"`. A reply is a JSON header with `type` and `bytes`, then exactly `bytes` payload bytes. The external tagging is forced: `serde_json` cannot pass `RawValue` through an internally tagged enum, and the slice has to reach the executor verbatim because the prepared-page key compares its raw text. Requests run one at a time, and errors echo the request generation.
- 2026-12-19 · M04 · Executor changes, section 3.5 item 3. "A new outer tile key alone cannot change the executor" held, so `pdf-page-ops` gained two defaulted additions and nothing else. `FileRequestIo::tile_slice` is called only when a page is prepared, so a slice that names an interned appearance document as `sha256:<hex>` keeps the key on the compact text. `release_prepared_tile_page()` backs `release`. The digest is SHA-256 of the base64 text, verified by the engine at `intern`. `release` drops both the prepared page and the interned documents. Existing hosts get the identity default.
- 2026-12-19 · M04 · Revision fence. `open` keeps the file handle and records its length and mtime. `tile_source()` returns the path with the mtime from open, reads stay inside the opened length, and a handle whose length or mtime changes answers `stale-revision`. An atomic replace keeps serving the old revision through the open handle.
- 2026-12-19 · M04 · Copies, section 3.5 item 4. The engine buffers each reply before writing its header, so a failed render never sends a partial frame. A tile must cover exactly `4 × width × height` bytes, and a read is capped at 256 MiB. That is one extra copy per tile (strip, reply buffer, pipe), counted once and left alone until M07 shows it matters. Packed tile bytes are left out; no W10 spike was run because nothing showed a need.
- 2026-12-19 · M04 · Cancellation, section 3.5 item 1. A kill followed by a fresh process served the next tile in 11.98 ms (macOS), 22.07 ms (Linux) and 51.48 ms (Windows) at the median, against 39–179 ms for one warm 4096×4096 tile. That does not break zoom reversal, so no between-strip cancel check was added to `pdf-page-ops`. On Windows a kill closes the launcher's control pipe and waits for the launcher to exit. The launcher exits only after a fresh `ActiveProcesses == 0` query, so its exit confirms the engine's death. After 5 s the fallback is `TerminateProcess` on the launcher (`KILL_ON_JOB_CLOSE`).
- 2026-12-19 · M04 · Client scope (W9). The desktop client sends `open`, `render`, `read` (`readViewerData`) and `close`. `Session` owns one view process per document, tags every reply with its process epoch, and drops replies from a killed process or for an older generation. `restart` is kill, then wait for confirmed death, then a fresh process at the same revision. `close` waits for exit and kills after 5 s. `intern`, `release` and `readViewerSlice` exist in the engine and are tested there. The client adds them when M05 (pressure release) and M08 (edits) need them. DjVu components on `open` are M06.
- 2026-12-19 · M04 · Lane check. `evb-viewer-next --view-check FILE LOG` runs the session checks against the real engine with no window, like `--probe`, and writes JSON lines. Kubuntu could not run it: the desktop build needs fontconfig development headers that are not installed there, and the binary built on BGK needs glibc 2.43. Linux x64 is covered by BGK.

- 2026-12-19 · D25 · Owner decision: Windows testing is limited to Windows-specific mechanisms and Windows-only blockers (section 0.3). M03 iterated on macOS and Linux and went to `bgk-win11` once with the CI-built executable; `desktop_native` now keeps the Windows x64 executable as an artifact for such runs. `bgk-win10` ran only frames and the floor.
- 2026-12-19 · D26 · Owner decision: visual design is not bound to the Electron app; behaviour, commands, locales, keyboard reach and accessibility are (section 0.3). D16's token port is a starting point.
- 2026-12-19 · M03 · D13 route. Route 1, GPUI 0.3.0's text system as shipped, fails: its wrapped text element and `LineLayout` index and x helpers walk glyphs in visual order. The probe shows GPUI's stock text beside the field: Windows reverses the wrapped Arabic lines (issue 438), Linux scatters them, and mixed lines on all three systems wrap `2026` before `עולם`. Route 2 was not built: a bidi fix inside GPUI is the same line layout placed in a vendored copy of the 8.9 MB `gpui` crate, and D08 prefers EVB code. Route 3 passed, with one substitution: `desktop/src/text_layout.rs` uses the engine's FreeText rules (`native/pdf-page-ops/src/text_layout.rs`: one unicode-bidi paragraph per line of text, UAX #14 breaks, grapheme clusters, hanging spaces) and its three faces, but shapes through GPUI's platform shaper one face at a time instead of harfrust, so UI fallback fonts (Japanese) keep working. Screen and PDF appearance may differ below a pixel per glyph; M08 checks appearance parity.
- 2026-12-19 · M03 · Platform shaping, handled in EVB code with no GPUI patch: a right-to-left run is shaped between RLM marks, because every platform shaper treats a run of only spaces and brackets as left-to-right and does not mirror it; each face is shaped separately, because cosmic-text lays out the faces of one right-to-left word in logical order; CoreText hangs a right-to-left run's trailing spaces left of x = 0. The probe logs how far any shaped glyph lies outside its cluster, and `platform_shaping_agrees_with_the_layout` runs the vectors through the real CoreText, DirectWrite and cosmic-text systems in CI. A headless GPUI Windows platform has no real text system, so the test builds the windowed one.
- 2026-12-19 · M03 · Accessibility. A custom text field reaches assistive technology through `Element::a11y_synthetic_children` (one TextRun per line, read by AT-SPI's Text interface) and the focused div's value (AX, UIA). GPUI 0.3.0 registers focus only on divs, so the focused input node cannot carry a text selection: caret and selection are not exposed. AT04 (M24) needs a D08 patch or upstream support. AccessKit activates on the first query on macOS, so the first AX read returns only the window frame.
- 2026-12-19 · M03 · IME. The field calls `window.invalidate_character_coordinates()` on every caret or text change; without it X11 places the input method's window at the window corner. Fcitx5's XIM frontend is over-the-spot by default, so on X11 the field receives only the commit while Wayland text-input-v3 delivers the preedit. An input method asks for bounds before the next frame, so the field lays out the current text for that query. `bgk-win11` needed the ja-JP basic language capability for the Microsoft IME; it was installed for the run and removed after, as were Fcitx5 and Mozc on BGK.
- 2026-12-19 · M03 · Display scale. GPUI's X11 backend keeps the `Xft.dpi` scale read at start: after a KDE output scale change it drew new frames at the old factor. Wayland, Windows (RDP 150% and back) and macOS (moving to a scale 1 display) followed the new scale.
- 2026-12-19 · M03 · Windows adapter. GPUI reports the Microsoft Basic Render Driver (WARP, vendor 0x1414) with `is_software_emulated` false, so the probe logs it as hardware; the feature level is 11.1 on both guests. While an RDP session is disconnected GPUI logs `unable to get cursor position: Access is denied` and keeps running.
- 2026-12-19 · M03 · macOS crashes. The first three macOS launches aborted with a crash dialog: the probe bound `secondary-` key strings, which GPUI's `KeyBinding::new` rejects with `unwrap()`, and GPUI runs the launch callback inside the launch Apple Event, so the panic unwound into AppKit and became SIGABRT. No user can reach it after the binding fix; any panic in a GPUI launch callback ends the same way, so the probe's panic hook logs and exits, and product code must not panic there (M11).
- 2026-12-19 · M03 · macOS lane. `--probe LOG X,Y` opens the window on the display attached last, a cua-driver virtual display, because GPUI 0.3.0 reports display-local bounds on macOS. cua-driver posts real input to the process in the background without activating it. The macOS input source and pasteboard are global to the owner's session, so macOS IME used the harness and macOS copy was checked through the probe's copy log, not the pasteboard.
- 2026-12-19 · M03 · Size (W8). The probe embeds the engine's three FreeText faces (1,017,452 bytes); stripped `evb-viewer-next` grew from M02 by 1,374,288 bytes on macOS ARM64 (8,604,928), 1,398,568 on Linux x64 (25,986,320) and 1,510,912 on Windows x64 (12,638,208). The field, layout and probe are 2,522 lines of Rust and replace no Vue yet; the FreeText editor port is M08. The `test-support` dev-dependency adds 44 packages to the lockfile, for tests only.
- 2026-12-19 · M06 · DjVu view protocol. `open` takes `components`, a list of `{name, path}` grants. A file that starts with `AT&TFORM` opens a DjVu session, and the `opened` reply adds `djvu: {epoch, pageCount, docType, pages}`, where a page whose component cannot be read has a `null` size. `{"djvuRender":{generation, page, mode, width, height, rotation, rect, maxBytes}}` answers `djvu-tile` with `x`, `y`, `width`, `height`, `stride`, `format: "rgba8"`, `present` and the counters `{epoch, componentReads, decodes, retainedBytes}`, followed by the RGBA payload. `width` and `height` are the page size after the clockwise `rotation`, and the engine rotates. `{"djvuRead":{generation, task}}` answers every `djvu-read` task except `render-page` from the open source. A refused `open` leaves the previous document serving, as a failed PDF `open` already did. The epoch counts successful DjVu opens in the process.
- 2026-12-19 · M06 · Shared decode. A session retains one RGB conversion per page, mode and target size, up to 128 MiB, and cuts every tile from it. Composed tiles therefore equal the full page by construction, and four tiles of Eusebius page 17 cost one decode (`decodes` stays 1, `componentReads` unchanged). A page over the budget is rendered per rectangle through the decoder's rectangle path: `huge-page.djvu` at its native 10000×8001 retained 0 bytes, and 64 times that size is refused by the decoder's limit with the session still serving. Composed tiles matched the `djvu-read` PPM oracle byte for byte at all four rotations for Eusebius pages 1, 17 and 80, `layered.djvu`, `color-text-stamps-maps.djvu` and page 2 of the indirect book, and in `evb-djvu` with the budget at zero.
- 2026-12-19 · M06 · Component grants. `open` opens each granted file and records its length and mtime. Every read checks both the handle and the path again, so a sibling that is missing at open, replaced or removed afterwards is refused per request (`changed after the document was opened`) while the other pages keep rendering. A name the index uses but no grant names, including one differing only in case, is `Missing DjVu component`, and a name granted twice refuses the `open`. A changed index file is `stale-revision`, as for PDF.
- 2026-12-19 · M06 · Desktop client. `engine.rs` sends `open` with grants, `djvuRender`, `djvuRead` and `release`, and checks DjVu replies once at the pipe (W2). An opened document's page count must equal its pages, and every size must be positive. A tile must be `rgba8` with a stride of 4 × width and exactly that many payload bytes. `Session` keeps its grants across a restart, and `grant` reopens the revision in the running process. The window picks DjVu by file extension, because the UI reads no document bytes (D09), and lists page count, type and sizes from the `opened` reply. D09's binary scan in `desktop/scripts/build-report.mjs` now looks for the DjVu crates (`evb_djvu`, `djvu_rs`, `djvu_iw44`, `djvu_jb2`, `djvu_bzz`, in `_` and `-` forms) instead of the bare word `djvu`, because the UI must name the protocol (`djvuRender`) and DjVu files. The narrowed markers still find `evb_djvu`, `djvu_rs`, `djvu-iw44`, `djvu-jb2` and `djvu-bzz` in `evb-engine`.
- 2026-12-19 · M06 · Grants in the UI. The rule is the Electron app's `resolveDjvuIndirectComponents`: a component name must be a plain file name whose canonical path lies in the index's own folder. Otherwise the whole open is refused. An absent sibling is left out of the grants, so the engine refuses only its page. An indirect document opens once without grants to read the `doc-info` names, then again in the same process with them.
- 2026-12-19 · M06 · Lane check. `evb-viewer-next --djvu-check FIXTURES LOG` runs P05 and P06 with no window. It sends every tile of a view at once, composes them, and compares the result with the `djvu-read` job's PPM at the same size and rotation, run through `evb-engine run`.
  - P05 on Eusebius: jumps 1, 17, 80, 1 fitted to 900 px; page 1 rotated 90°; pages 2 and 3 as a spread; 80 thumbnails at 120 px; a 512 px centre crop of page 17 at its native 2956×4328, with 22,362 ink pixels; then `release`.
  - P06: page-one `djvuwin` word zone (0,0)–(200,30) and an empty page two, bundled and indirect. Bookmark `#p0002.djvu` reaches page 2. On a copy, a sibling removed while open is refused (`changed after the document was opened`) while page 1 keeps serving. After reopening, that page has no size and is `Missing DjVu component`.
  - Spread and thumbnails are session requests here, because facing mode and thumbnails have no viewport until later stages. In-window P05 timing is M07's.
  - Single-run timings are in `.devkit/gpui/M06/`, not the numbers table. The derived reversed book stays with M16.
- 2026-12-19 · M06 · Windows and Mac lanes. `bgk-win11` ran the batch once (D25): no engine or launcher left, 20 engine processes over the run (view sessions and oracle jobs) and at most 2 at once. On the Mac only the windowless `--djvu-check` ran (section 18 item 11).
- 2026-12-19 · M06 · Repaint on X11. Under BGK's default X11 (Xwayland), the window kept showing "Reading page sizes…" after the read had finished. strace shows the engine answered and closed 19 ms after launch. The new lines appeared only after the next X event, a resize. Under Wayland they appeared at once. The PDF path of the same window does the same, so it predates M06. It affects any result a background task hands to an idle window, so it is routed to M05's presentation work.
- 2026-12-19 · M05 · Planner (`desktop/src/layout.rs`, W3). The goldens in `desktop/tests/fixtures/viewport-geometry.json` were recorded from `pdfViewportGeometry.ts`, `buildPageLayoutMetrics`, the DOM visibility reader, `createPdfPageViewport`, the pixel grid, zoom steps and fit at the working base: 23 single-view layouts (Nöldeke, Reckendorf, typeset, mixed, wide-middle and a 120-page book at 0.5–2.1, with and without device-pixel snapping), the unit test's hand-built geometries and R01. The Rust planner reproduces all 4,651 projection answers and every page transform within 1e-9, by keeping the TypeScript's arithmetic order. Single-page rows only (facing is M15). The browser's physical scroll segments are not ported: scroll offsets are `f64` and pages are placed relative to the viewport (W1). The Rust planner is 783 lines against about 2,700 lines of TypeScript geometry, so W8 needs no note.
- 2026-12-19 · M05 · R01 reproduces BASE unchanged. Two 100×100 pages at x=0 and 120 in a 500-wide viewport, current page 2: [50,70) gives the indicator page 1 (partial tie, first wins), [0,100) keeps 2 (wholly visible), [150,160) shows no visible page. No behaviour decision is needed.
- 2026-12-19 · M05 · Tile identity and residency (`desktop/src/tiles.rs`). A key is document (one per open, never the path), revision, slice digest (live edits included), page, total rotation, exact device scale and the raster rectangle. The view process answers in order and the session drops replies of an older generation, so the cache keeps its requests in send order and retires the ones ahead of a delivered reply. A shed or closed tile goes back to the ledger only after a frame painted without it: GPUI 0.3.0 removes an atlas texture once its `RenderImage` is unpainted and released.
- 2026-12-19 · M05 · Ledger, the first policy (`desktop/src/ledger.rs`). Every host runs the ≤2 GiB row of section 5.5 in M05: 48 MiB of CPU tiles and 48 MiB of their GPU copies, one request in flight, no speculative tiles. The visible view is reserved first. Old tiles stay only inside what is left after room for one more view of the current size, so navigation with a full ledger reserves at once. 48 MiB rather than 32 (section 5.5): across 126 Linux rests of a 1000×760 window at scale 2 the largest visible view is 20.0 MiB (Reckendorf at 270%), so a view plus room for the next is 40 MiB; 32 MiB would make every navigation wait for shed tiles.
- 2026-12-19 · M05 · Presentation (`desktop/src/viewport.rs`). A canvas paints each tile with `paint_image` from an `Arc<RenderImage>` kept across paints. The engine's straight RGBA becomes GPUI's BGRA on the reply thread, never on the UI thread. Tiles of the same page at another scale stand in, scaled, until the new ones arrive. Wheel zoom follows the Electron gesture: `exp(Δ·0.0016)`, 2.5× with Cmd on macOS, new tiles after a 180 ms grace. The page shadow scales with zoom (#2516). Rotation is reached through the toolbar, as in Electron, which binds no key to it. A typed page number and Enter jump, until M11 brings the page field. In single-page mode the wheel turns the page at either end.
- 2026-12-19 · M05 · Tile size (W10). Keep the 512-pixel default. One seven-step scripted run per size and lane gave these worst step times in ms (BGK X11 / BGK Wayland at scale 2 / Windows 11 at scale 1 on WARP): 256 at 144.94 / 132.69 / 66.9, 508 at 149.50 / 144.50 / 50.6, 512 at 134.84 / 133.44 / 49.9, 1024 at 148.39 / 144.03 / 50.9. Requests on Linux and Windows were 387 and 81 at 256, 104 and 34 at 512, 38 and 10 at 1024. 512 had the lowest worst step across the two Linux backends, including the 513 and 516 controls. On Windows every step lands on a multiple of the 16.7 ms frame. 508 to 1024 stay within three frames, while 256 needs a fourth and 2.4 times the requests of 512. 516 was one frame faster on Windows (41.4 ms) but slower to open on Wayland. 1024 needs fewer requests but sheds and refills in coarser pieces. macOS is measured by the hosted milestone job (D27).
- 2026-12-19 · M05 · Defects the lanes found and fixed before landing: a rest was logged while the ledger still refused wanted tiles, so a capture showed part of the page blank; and after shedding, the frame that gave the bytes back was the last one, so refused tiles waited for unrelated input. A rest now needs every wanted tile painted, and a frame that releases bytes while tiles are missing schedules one more.
- 2026-12-19 · M05 · Lanes. `--log` writes each rest with the page boxes in window device pixels and the matrix the engine rendered them at; a lane captures the window there and compares it with `evb-engine run renderPageTile` of the same matrix (pass: luma correlation ≥ 0.75, 0.1 above each neighbouring page, and ≥ 99% of pixels within 2 levels). Linux input is a uinput tablet and keyboard through KWin on X11 and Wayland; XTEST from `xdotool` did not reach the Xwayland window. Linux captures come from KWin (`spectacle`): `import` read a stale copy of the window under Xwayland in 5 of 25 rests, with the toolbar still showing the previous zoom. Windows input is SendInput with UI Automation for the toolbar. `--script`, `--cycles` and `--pause` drive the viewer without input for the spike and G09.
- 2026-12-19 · M05 · DjVu uses the same planner and tile budgets as PDF. The engine keeps a conversion until the viewport releases it. On X11 a failed initial open left the loading frame visible in four of four no-input trials. Preparing the first DjVu session on a background thread before opening the window showed the error in all four repeats. M07 counts that work from process creation.
- 2026-12-19 · M05 · G08 and the P03 thin strokes. At 210% the two P07E captures have the same RGB hash. Each has 62 pixels outside the two-level tolerance, 31 at each rounded bottom window corner. The high-zoom P03 X11 capture had 99.0281% of pixels within two levels and a maximum channel difference of 143. Against the viewer's own 512-pixel tiles of the same rest, stitched, every P03 capture pixel is identical on X11. On Wayland only the same 62 corner pixels differ. The deltas lie between two engine renders: the lane's reference renders the visible area in one request, and the raster of this JPEG scan (`evb-pdf-tile`) picks the neighbouring source sample in single device columns, depending on the request's origin. Every differing pixel equals the other render's value one pixel away. Ink agrees within 0.05%. At the P03 scales (1.0007× to 3.17× the scan) every scan column is still shown in both renders. Electron renders through the same `renderPageTile`, tile by tile. So there is no thin-ink loss and no presentation fault, and the native window introduces no regression. Evidence in `.devkit/gpui/M05/g08/`.
- 2026-12-19 · M05 · Owner's Mac. Two lane runs put agent UI on the owner's screen: a session-tap wheel helper moved the cursor, and a viewer placed with `--at` on the "last attached" display showed windows. Both lanes were stopped and removed with the placement code. From then on no window or input runs on the Mac (section 18 item 11); its results are not counted.

- 2026-12-19 · M09 · Packaging route (D18, W10). `electron-builder` 26.15.3 `--prepackaged` packages a non-Electron directory into NSIS, DMG with update ZIP, and deb; no NSIS, deb or AppX scripts were written. `desktop/scripts/package.mjs` handles its Electron assumptions: `executableName` per platform (on macOS it names the bundle), `packElevateHelper: false` (the elevate helper serves electron-updater), an Electron-style `resources/` folder (the deb target always writes its AppArmor profile there), a homepage, `Depends` from what the binaries load (libxcb, xkbcommon, Wayland, Vulkan, fontconfig, freetype, and a libc6 floor read from the binaries) instead of Electron's GTK set, and the BCJ filter the shipping `afterPack` hook sets, because Nsis7z skips PE entries in BCJ2 streams. BCJ costs 968,841 bytes against BCJ2 on this payload.
- 2026-12-19 · M09 · Package identities under D12. NSIS installs per user to `%LOCALAPPDATA%\Programs\evb-viewer-next` with the uninstall key `3cc8c0d2-7487-5a55-b3c4-c8048b406968` derived from the app ID, writes nothing under `HKCU\Software\Classes` and omits `build/installer.nsh` (U0). The DMG holds `EVB Viewer Next.app`, ad hoc signed as `com.evb.viewer.next`. The deb `evb-viewer-next` installs `/opt/EVB Viewer Next`, a `/usr/bin` alternative and electron-builder's AppArmor profile `/etc/apparmor.d/evb-viewer-next` (unconfined with `userns`, not needed by the native app, removed with the package); `apt remove` leaves the package in config-files state because of its `postrm`, so uninstall is `apt purge`. The Windows executable carries no icon or version resource (`signAndEditExecutable: false`); M26 embeds them at build time.
- 2026-12-19 · M09 · The M09 deb was built on Ubuntu 24.04, so its libc floor is 2.39. The glibc 2.35 ceiling of section 13.1 needs a 22.04 build environment at M26.
- 2026-12-19 · M09 · Print preparation. The UI runs the job Electron runs, `printLayoutFile` with `single auto`, and prints the source when it writes nothing. `engine::run` is the one-shot job client for it; an output is a relative path inside the job scratch (`<job>/output`), checked at the pipe (W2). A `run` engine now gets 5 s to exit after its result, so the Windows launcher exits cleanly; it printed "Process supervisor failed: The pipe is being closed" and exited 1 when the control pipe closed first.
- 2026-12-19 · M09 · macOS print. The existing Swift helper gained `--save-to <file>`: the same PDFKit print operation with the job disposition set to save, no panel and no activation. Electron passes one argument and is unchanged. PDFKit draws an annotation appearance form without `/Resources` in black, a fixture defect only: the engine's markup and ink appearances set `/Resources`.
- 2026-12-19 · M09 · Print to file. On macOS and Windows, `--save-to` requires a new output name even when the engine prepares a different input. The Swift helper also checks direct requests. Existing files, aliases and dangling links are refused before submission. The printer takes a path, so another writer can still claim it after that check.
- 2026-12-19 · M09 · Linux print. `ashpd`'s print replies fail on real backends, in 0.13 and 0.14: its optional settings use `#[serde(with)]` without `default`, so a reply without `orientation` fails, and KDE's `yes` fails a boolean field. The UI calls `org.freedesktop.portal.Print` over `zbus`, already linked, and reads only the token. Only an unreachable portal falls back to CUPS; after the dialog has been shown, every outcome is reported as is. KDE's `PrintPortal::Print` (Plasma 6.6 and master) answers a successful `lpr` with "other" and a failing one with its exit status, so the UI reports that answer as delivered but unconfirmed. The lane ran the real portal with its GTK and KDE backends in a private D-Bus session on BGK's Xwayland display and pressed Print through AT-SPI.
- 2026-12-19 · M09 · Windows print. The engine's existing print raster policy (180 DPI, at most 100 pages and 64 MP) renders PNG pages, and the UI draws each at its physical size, shrunk to the printable area when larger, into the GDI context of the chosen printer. The dialog is `PrintDlgW`, which needs no owner window at M09; the windowed app passes its own later. A second Windows driver and a physical printer were not tried (section 18 item 4).
- 2026-12-19 · M09 · Profile inspector (U1). One read-only walk over the user-data folder and, when given, the app-state folder that holds the document store (`--inspect-profile USER_DATA [APP_STATE]`). Chromium's files count as understood and are not read. Files the old app's recovery would delete are understood and say so. Witnesses are compared as `sameWitness` does. Paths from profile JSON are only stat'ed and hashed, never followed as links. The fixture came from the TypeScript store through a throwaway script (W3); its JSON files are stored as `*.json.fixture` and its `.tmp` files likewise, so they stay byte-exact and outside prettier and `.gitignore`, and the test restores their names. The inspector is 1,520 effective lines with no TypeScript counterpart, a mode U1 requires (W8).
- 2026-12-19 · M09 · Size worksheet method. Bytes per Rust line were settled with a number (W10): removing the 1,520-line inspector from a macOS arm64 release build removes 116,208 bytes (76 per line), against 322 per line from M02 to M09, which includes GPUI subsystems linked for the first time. The worksheet uses the first rate for the expected feature UI and the second for the upper bound.
- 2026-12-19 · M09 · macOS lane under the owner's binding of 19 December 2026: no agent window on the owner's Mac. Print ran to a file with no panel, and the package was installed and uninstalled without Finder (`hdiutil attach -nobrowse`). The installed bundle ran only in window-free modes, once through LaunchServices (`open -g -j`) before the binding was tightened to no app launch at all. The installed package opened a window on Linux and Windows 10. Windowed launch of the M09 macOS package remains unverified (section 18 item 11). M02 used a different, throwaway bundle.
- 2026-12-19 · M05 · Windows 11 lane (`bgk-win11`, build `5cc87a3972`, scale 1, Direct3D 11 on WARP). Real input came from SendInput, and toolbar buttons were pressed through UI Automation. P02 matched the engine render at 11 of 11 rests, P03 at 4 of 4 and P04 at 6 of 6, with at least 99.93% of pixels exact; every P03 rest was exact. No capture showed another page. All ten G09 closes returned the ledger to zero. The private working set shows no upward trend. It repeats a four-cycle pattern near 19.3 MiB, trimmed to 15.2 MiB at cycles 3 and 7. So the literal cycle 3 → 10 comparison reads +26.3%, while in phase cycle 3 → 7 is −0.1%. A 25-cycle run never exceeded its first cycle by more than 0.7% and ended at 13.3 MiB. The first two batches stopped before any capture: the harness could not read the open log, then a Windows notification held the foreground. The lane now reads the log with shared access, focuses the viewer through its own input, and names the foreground window if focus fails. In one batch a UI Automation lookup of the rotate button returned no element after five passing P04 rests. The repeat passed, and the lane now lists the exposed tree on such a miss. D27 needs no further Windows run at M05. Evidence in `.devkit/gpui/M05/windows/`.
- 2026-12-19 · M05 · X11 idle repaint (routed from M06). On BGK X11 each launch got only the file path: no log, script, input, activation or resize. KWin captured the window after about 3.5 s. Each valid capture had to equal a logged control capture, which was itself checked against the engine render (PDF) or M06's verified page 1 (DjVu). Each corrupt capture had to show "Cannot open". At `5cc87a3972`, 15 of 16 launches passed, but corrupt-PDF launches 2–4 stayed on "Opening…". Under Xwayland, an open that finishes before the window is first presented, with no tile to follow, is not redrawn. The DjVu fix (`38840c5526`) resolved only DjVu opens before the first frame. `29382ad8c1` resolves every initial open that way. At `29382ad8c1` all 16 launches passed: four each of a valid and a corrupt DjVu and a valid and a corrupt PDF. Later updates reach an idle X11 window: the G09 reopens after 1.5 s of quiet drew their tiles with no input. Evidence in `.devkit/gpui/M05/idle-x11/`.
- 2026-12-20 · D27 · Owner decision: Nightly-speed verification (section 0.3). One system per stage, Windows only for Windows-only blockers, macOS windows at M10, M24/M25 and M27 through the hosted job, paired performance at M07 and M25 only, parallel stages after M10. G08, the OCR gate, the denylist, D24 and the safety rules are unchanged. GPUI stays; a webview shell was rejected.
- 2026-12-20 · M19 · Job supervisor (`desktop/src/jobs/`). One supervisor per process owns every durable engine job of every window. Each attempt runs one `evb-engine run` process through `engine::RunProcess`, the one engine client, which `engine::run` now also uses. Every report carries its attempt ID, and the supervisor alone decides what reaches the caller: a report of a superseded attempt, or one that arrives after a stop was asked for, is dropped and counted. A stop wins over whatever the engine did meanwhile, so an output finished during a cancel is discarded. `Cancelled` is sent only once the engine is proven gone, and the workspace is removed after that.
- 2026-12-20 · M19 · Stop is an immediate kill, as at BASE (`electron/engine.ts` stops with `terminateDetachedChildProcess(child, 0)`). The engine's own cooperative cancel, on a failed progress write, is not relied on. The engine starts no process of its own, so on Unix the owned tree is the engine; on Windows it is the Job Object of the M04 launcher, and the supervisor adds no Windows-specific code. No `bgk-win11` run was needed (D27).
- 2026-12-20 · M19 · Limits. Engines running at once across all windows: half the logical cores, at least one, the core bound of BASE `resolveMainJobBrokerCapacity`. The memory bound and the tier floors need the host profile and stay with M25. Queue limits as at BASE: 256 jobs, 64 per owner. Closing a window cancels its jobs.
- 2026-12-20 · M19 · Scratch ownership. Each job scratch directory holds an owner file locked for the owner's lifetime. The operating system drops the lock when the process ends however it ends, so the startup sweep removes exactly the scratch whose owner is gone, at once, with no PID reuse question. BASE records a PID and start time and waits 24 hours. Scratch whose worker's exit is not proven stays locked until the process ends. Locks are released with an explicit unlock: on Unix a lock belongs to the open file, which a child forked by a parallel spawn shares until it execs, and 8 parallel test runs showed a closed-only lock still held at the next claim.
- 2026-12-20 · M19 · Checkpoints. The BASE key (SHA-256 of the canonical job and each input's size with its first and last 64 KiB) and the BASE 24-hour sweep of `engine-checkpoints/` are kept. The slot record adds the attempt and the engine build (size and modification time of the executable). A slot whose record does not match is cleared before the attempt starts, so stale scratch is never resumed. A cancel discards the slot; a failure, an engine crash or shutdown keeps it for a retry. M12 integration point: the `CheckpointStore` trait (claim, settle, sweep); `DirCheckpoints` backs it with directories until the store does.
- 2026-12-20 · M19 · Shutdown clocks (`jobs/shutdown.rs`), ported from BASE `shutdown.ts` and `createShutdownPhaseRunners.ts`: steps bounded at 8 s each; graceful quit arms 23 s (20 s cleanup and a 3 s margin) only once preservation settles, with no global preservation cutoff; fatal arms 113 s at the request; system shutdown arms 4.5 s and drops a pending relaunch or update install; a retryable preservation failure holds a graceful quit with no cleanup and no clock. Unit checks run each clock at 1/100 scale and check which one fires and when. The coordinator is not yet wired to the window's quit, which M14 owns.
- 2026-12-20 · M12 · The store is one module tree under `desktop/src/store/`, not wired into the window yet: M08's save path calls `DocumentDirectory::save`, and M11's document grants open a `Store` on the native profile. It reads and writes the old app's layout (`documents/<id>/manifest.json`, `r<id>.<ext>`, `drafts-*.json`, `signed-originals/<id>.json`, `.<name>.evb-replaced`, `<name> (original).<ext>`, `<name>.evb-atomic-replace.json` and `.bak-*`). Kept-original notices (`kept-original-notices.json` in user data) stay with the caller: the store returns the kept path.
- 2026-12-20 · M12 · The witness, fact and same-witness code of the M09 inspector now comes from `store::witness`, one owner for both.
- 2026-12-20 · M12 · Crash points are named calls (`drill::point`) that do nothing outside tests. The interruption checks start the test binary again as a child that stops at one point, kill it (SIGKILL, `TerminateProcess` on Windows) and recover in the parent.
- 2026-12-20 · M12 · The replacement journal runs where Electron runs it, the Windows fallback when one-call replacement meets a sharing violation, and its recovery runs on every system whenever a journal exists. The journaled path is forced by a drill on every hosted target. On hosted Windows, a second process holds the destination open without delete sharing (read, and read-write): Save and Save As fail as in the old app, the file keeps its bytes, no staging copy, backup or journal stays beside it, and the next Save after release publishes. The real-app check follows when save is wired in (M13).
- 2026-12-20 · M12 · Symbolic links. `assertNoSymlinkPathSegments` refuses a destination any of whose segments is a link, except macOS's `/tmp` and `/var` into `/private`; the store ports that rule exactly. A destination enters the store with its folder resolved, at open and at Save As, so a folder reached through a link saves where it pointed then, and only a link swapped in afterwards, or a destination that is itself a link, is refused before anything is written. The first M12 push lacked the macOS exception and failed on the hosted macOS runner, whose temp folder lies under `/var`.

- 2026-12-20 · M07 · BGK's X11 lane is Xwayland inside the KDE Wayland session, not a native Xorg server. Under it, `import -window` returned the frame before the last one presented: at `7db2d513e5` every native P05 run failed exactly one DjVu jump with an identical score (page 17 at 0.234, or page 80 at 0.112), while the paint trace showed the target page ready before the capture and Electron passed every jump. The native pilot capture now reads KWin's composited output (`spectacle`) on X11 as on Wayland, as M05's lanes already did. Earlier evidence is unaffected. M01's Electron captures come from the renderer (`Page.captureScreenshot`). M05's captures, the X11 P07E edit among them, and M06's window check came from KWin. The `import` route existed only in the M07 native harness, where P02 and P04 took one capture each, of page 1 at rest before any input; all 12 matched (0.987 and 0.981 in every run), and no timing or memory column depends on a capture. Only P05 captured right after a change, so only P05 is re-measured.
- 2026-12-20 · M07 · Pairs and pin. Each X11 pair ran Electron and the native pilot back to back on BGK, five measured pairs after one warm-up, order alternating, against one `evb-engine` (`c0167f17…`, byte-identical for both apps and for the release track's P01 and P05 batch, section 14.4, evb-pdf-rs with #2528 and #2530). P01 comes from the release track's batch at `7db2d513e5`. P02, P04 and P05 were re-run at `c960c09f0f` (UI) with the harness at `e0076fd440`, because the release track's P02 and P04 blank-or-stale columns used the M01 reader, which counted Electron's stretched older raster as ready while the native trace counted its own as stale. Those two columns of the release-track batch are not comparable between the apps. Its time and memory columns compare the apps fairly within that batch, but its P02 times sit above the re-run for both apps (process signal 2,294 and 314 ms there, 1,337 and 214 here; native over Electron 0.14 and 0.16), so section 16 takes P02, P04 and P05 from the re-run and P01 from the batch. P05 there is void (the capture defect above).
- 2026-12-20 · M07 · Blank and stale are reported separately. The M07 reader counts a visible page that shows an older raster stretched to the new scale as stale for both apps, and blank as nothing drawn. On X11 the blank-or-stale interval is shorter for native in every case (P02 68 against 83 ms, P04 621 against 785, P05 69 against 133). Blank only is 0 for both in P04 and shorter for native in P05 (53 against 117 ms, the fresh page after a jump).
- 2026-12-20 · M07 · P02 page-entry blank, the one metric where native is worse: 34 ms in all five runs, Electron 0. When page 2 scrolls in, the viewport has planned tiles only for pages that meet it (`Viewport::plan`, `tiles::grid`), so the page's first tiles start decoding as it enters. Electron showed no blank frame in any run. Not fixed in M07: forward read-ahead is memory-tier policy in section 5.5, which permits it from the >2 GiB tier after measurement and keeps the ≤2 GiB tier demand-first. Routed to M15 (navigation refinements and the section 5.5 budgets), which must keep blank only at 0 on P02 for tiers that allow read-ahead and report the ≤2 GiB tier's interval.
- 2026-12-20 · M07 · lavapipe lane. With only the Vulkan loader pointed at lavapipe, GPUI fell back to GL on the Radeon: it ranks every Vulkan and GL adapter by device type before backend, and a hardware GL adapter outranks a CPU Vulkan one. The harness rejected that run (backend `gl`, adapter radeonsi, not software). The lane now forces Mesa GL to llvmpipe as well, so both adapters are CPU and Vulkan wins.
- 2026-12-20 · M07 · Second-window teardown (section 4.2). `--teardown-check LOG 10`: window A idles while B opens, draws and closes ten times, with a still mark after each phase. Windows (D3D11 on WARP at the GPUI pin): after the last close the private working set is below the idle start, so the missing D3D11 cleanup did not keep memory here. Wayland keeps 45% of what B added. X11 keeps 99.6% (8.2 MiB), and the harness flags it (kept over 50%). `/proc/PID/smaps` puts all of it in anonymous heap, none in DRM or memfd mappings. With glibc forced to trim (`trim_threshold=0`, `mmap_threshold=65536`, one arena) the kept part falls to 3.6 of 5.6 MiB, so about 4.6 MiB is freed heap glibc holds and the rest is live heap the next open reuses: from close 3 to close 10 it moves 3.53 to 3.64 MiB. Bounded, so not a leak. Attribution of the 3.6 MiB goes to M25's leak work.
- 2026-12-20 · M07 · G09 on Windows. Three ten-cycle series of the same build read 11.5%, 12.1% and 11.4% from cycle 3 to cycle 10, over the 10% line. Every series dips by 4 MiB in both working set and private commit at cycles 3 and 7, and cycle 10 sits half-way (18.3 to 18.4 MiB). The other cycles hold 20.3 to 21.3 MiB and commit 27.7 to 32.6 MiB across all 30 cycles, and the reservation ledger is empty at every mark. No growth: the cycle-3 sample falls on the dip.
- 2026-12-20 · M07 · G09 growth rule. The check compared single samples at cycles 3 and 10, so a working-set dip at cycle 3 tripped it with no growth. `evaluateCycles` and the teardown judge now compare the median of quiescent cycles 2–4 with the median of cycles 8–10, more than 10% to investigate, with the ledger check unchanged. The three Windows series read −0.40%, −0.17% and −0.72%, and the X11 and Wayland teardown after-close series 0.14% and 0.03%. Longer series stay M25's.
- 2026-12-20 · M07 · Linux start-time bias. Since M01 the Linux process start (`readLinuxProcessStartEpochMs`) read the wall clock after awaiting a `getconf CLK_TCK` spawn begun beside the uptime read, so every start came out late by that wait and every "process start to" interval read short by it. On an idle BGK the wait is 1 to 5 ms; under `pnpm verify` it reached tens of ms and failed the pre-handshake unit test, and with `getconf` slowed to 100 ms that test read −12 ms. Uptime and the wall clock are now read back to back. The M01 Linux baseline and the M07 pairs ran on a quiet host with one function for both apps, so their comparisons stand; their absolute Linux start intervals may read up to about 5 ms short.
- 2026-12-20 · M07 · Targets on the Windows guest, which is not the constrained PC (section 18 item 1): G02 9.7 MiB private working set at blank idle (≤80), G03 71.8 MiB settled on P02 (≤200), both through WARP. G08: every page check matched, X11 pairs and smoke runs included, with no wrong-page frame; the pilot saves nothing, so saved bytes wait for M17. G09: above. For M10's line 3 (no worse than A by more than 10% in time to first correct page, settled reading memory and blank idle memory) the first reading holds on Linux X11 against paired A and on Windows 11 against M01's A; macOS and Windows 10 are read at M10.

- 2026-12-20 · M08 · The pilot reuses the D13 field for a FreeText draft. Page text, selection and the accessible page share the engine's logical text and character metrics. The page transform places each selection rectangle independently, including the two separated pieces of the mixed-direction selection. Reading existing FreeText annotations also populates the accessible page on a fresh launch.
- 2026-12-20 · M08 · One highlight and one note use the same edit history across saves. The live preview uses engine appearances. Save to a new file runs `SaveMutations`, checks the source revision and reopens the copy. Undo and redo after save keep the annotation IDs. The pilot leaves the full document store, journal and save lifecycle to M12 and M13, and the other tools to M17.
- 2026-12-20 · M13 · The goldens come from the TypeScript modules themselves: a driver feeds `desktop/src/history/goldens/scenarios.json` to them and writes `traces.json`, and the Rust tests replay the same steps. An inverse that may run off the UI thread is two calls on the ledger, `begin_*` and `finish`, and settles against its entry's position when it finishes, as the TypeScript `undoTimeline` does after its await. The ledger returns each dropped command once to the caller, which releases what it holds.
- 2026-12-20 · M13 · Annotation command costs count each side of a change in full, an upper bound of the TypeScript estimate, which counts a subobject shared by both sides once. Kind-specific field normalization, shape stable-key aliases, foreign records, replies, page-scoped reads and renumbering stay with M17 and M18.
- 2026-12-20 · M13 · A20 and A21 are covered here (M12 landed the store without app commands). Ctrl/Cmd+S saves in place through the store and Shift+Ctrl/Cmd+S opens Save As, which proposes the current file name as Electron does; M08's Save copy folds into Save As. A document gets its store directory at its first Save, after the open-time revision check, so opening a file leaves nothing in the profile. NeedsSaveAs opens the picker. A refused publication after the working commit settles the frontier against the working bytes only (`preserveSavedBaseline`), so the next Save or Save As publishes those bytes without a second write. The store root is `store::native_root()`, a stand-in for M11's `application::profile_root().join("document-store")`, with `EVB_NEXT_STORE_DIR` for tests and rehearsals. Undo and Redo follow `useTabsShellBindings.ts`: exactly one of Ctrl and Cmd, so Cmd+Y is no longer Redo on macOS.

- 2026-12-20 · M11 · The process that holds the Next profile lock owns settings and activation. A later launch resolves its own relative paths before transferring the batch over a local socket. Up to four opens run concurrently. A stalled probe gives way to ready items after 1.5 seconds. Cancellation retires delivery immediately and keeps each outstanding worker in the limit until it returns. A document grant binds an open file and the M12 revision witness. A duplicate focuses its document. Different documents have separate windows until M14.
- 2026-12-20 · M11 · Cargo runs the Node exporter over the shared app messages and reader command descriptors. It embeds nine compressed catalogs and 29 command definitions. The active language loads independently. Toolbar, F10, shortcuts and platform menu actions check the current target before dispatch. The settings writer preserves unowned fields. On Linux the toolkit's fallback close prompt left Escape unhandled and clipped the warning. The workspace now owns that dialog, defaults to Cancel and restores the focused field. The D12 product name selects the profile, menu and window title.
- 2026-12-20 · M26 · Keep the D12 default for ordinary builds. Use private, non-published versions for the production-identity rehearsal. On Linux only the package manager replaces the app. Verify a higher repair with the prior binary unable to start.

- 2026-12-20 · M14 · One session coordinates the windows. A document owns edits and publication. Each tab owns its draft, navigation and tile reservations. A shared reader holds one engine per open revision. The two visible linked views charged 32,409,680 and 13,537,280 GPU bytes just after transfer in P08. The pool and memory-tier checks belong to M15. The M14 diff against `70239347ac` adds 6,840 net Rust lines under `desktop/src` including tests. The Windows x64 CI viewer executables at `e6ae79c071` and `8671d3b3d1` measured 18,746,880 and 20,225,536 bytes. With BCJ and one LZMA2 block (1 MiB dictionary), they measured 5,777,785 and 6,127,737 bytes. The 349,952-byte increase is the packed executable delta. The complete installer is measured separately at M26.
- 2026-12-20 · M14 · Keep Next's checkpoints in `workspaces/` and working copies in `documents/` under its own `document-store`. The destination must acknowledge a durable checkpoint before the source releases a tab. A failed claim, missing working copy or failed restore cannot certify an update. The updater receives the recovered document count only after all claimed windows and tabs open. Production profile migration and rehearsal remain with M26.

## 18. Needs the owner

Add an item the moment you find it. None of these blocks building (AS4). Items 1–5 are waived for Nightly publication (D24) and block M29 unless the owner waives them there too.

1. A physical Windows 10 PC with a rotating disk and 2 to 4 GiB of memory, for G03, G04 and G06 and the cold-start study of section 6.2. M07 read G02 and G03 only on `bgk-win11` through WARP.
2. A Windows PC with an old integrated GPU, for G05 and the device-loss drills of section 4.2.
3. A Windows ARM64 device with a display, touchpad and printer driver.
4. A physical printer on each system for P12.
5. Live screen-reader sessions: Narrator or NVDA, VoiceOver and Orca, one short transcript each (section 8.3).
6. The Store account and submission (M26, M29). Windows and macOS signing and notarization for Nightly run inside `release.yml` from repository secrets (D24) and need nothing from the owner.
7. The go-ahead for M29 and M30 (D23). M28 was given on 19 December 2026 for Nightly.
8. Any veto of AS1–AS8.
9. The `bgk-win10` `clean-baseline` can no longer sign in automatically: the test account's password expired on 11 November 2026 (42-day default), so every revert stops at "password expired". M02 got past it by changing the blank password to blank at the console in its disposable run. A lasting fix sets `PasswordNeverExpires` from an elevated session and retakes the baseline following fleet `docs/windows-bgk-win10.md`. The same expiry had stopped `bgk-win11`'s automatic sign-in, and M02 repaired it with `PasswordNeverExpires` on `evb`. Resolved 19 December 2026: the baseline was retaken with password expiry disabled, and M03's `bgk-win10` run signed in automatically.
10. Harness lane at M03: the macOS IME (Japanese commit and cancel) ran through the GPUI test harness, because switching the macOS input source is global to the owner's session and agents run there hidden. A real-input macOS composition needs a macOS session the agents may own, or the owner at the Mac once.
11. The owner's Mac must stay free of agent UI. No app launch, `open`, dialog, input tool or virtual display there. M06 ran only the windowless `--djvu-check` on macOS and checked the DjVu window on BGK (X11 and Wayland). M09 installed and uninstalled the DMG and ran the installed bundle only in window-free modes. Under D27 the macOS window and real-input checks (the installed launch, M05 P02–P04, P07E, G09 and the failed-open first frame) are covered at the M10 milestone by the release track's hosted macOS job. Stages in between record nothing for macOS windows. That job also takes the M07 pilot column (P01–P05 with the M07 reader).
12. A real Mac for the M07 pilot numbers. A hosted macOS runner is a virtual machine on shared Apple silicon, so its times and memory cannot stand for an owner-class Mac, and the owner's Mac must stay free of agent UI (item 11). The hosted M10 column is reported with that caveat.

## Appendix A. Reader command and keyboard reconciliation

These are review checkpoints at BASE. The command descriptors cover an important subset. Reconcile the native menu, context actions, sidebar controls and automation separately. A command is complete only when visible state, disabled state, shortcut routing, focus restoration and actual effect agree. Links point to the descriptor or binding definition. The acceptance text is proposed.

| ID | Command | Stage | Visible acceptance |
|---|---|---|---|
| A01 | [capture-region](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/packages/contracts/readerCommands.ts#L62) | M22 | Select across scaled content, copy the exact region to another application, cancel without modifying the source |
| A02 | [continuous-scroll](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/packages/contracts/readerCommands.ts#L68) | M15 | Toggle at an intermediate page, preserve anchor and current-page indicator through resize |
| A03 | [crop](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/packages/contracts/readerCommands.ts#L74) | M18 | Apply to a selected subset, reopen and remove the crop, inspect effective page geometry |
| A04 | [drag-mode](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/packages/contracts/readerCommands.ts#L80) | M15 | Pan with mouse and trackpad, release capture outside the window, preserve text caret in fields |
| A05 | [export-docx](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/packages/contracts/readerCommands.ts#L86) | M20 | Export two columns and mixed RTL content, inspect a real document package, cancel before publication |
| A06 | [actual-size](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/packages/contracts/readerCommands.ts#L92) | M15 | Restore the reference zoom definition after fit, DPI and monitor changes |
| A07 | [fit-height](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/packages/contracts/readerCommands.ts#L98) | M15 | Keep the current page fully framed when header or footer geometry changes |
| A08 | [fit-width](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/packages/contracts/readerCommands.ts#L104) | M15 | Recompute after sidebar and split changes without late vertical movement |
| A09 | [fullscreen](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/packages/contracts/readerCommands.ts#L110) | M11 | Enter and exit with keyboard and system controls and restore previous bounds and focus |
| A10 | [navigate-back](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/packages/contracts/readerCommands.ts#L116) | M14 | Return to the prior semantic page anchor in the same book. Check current zoom separately from recent-file restoration in [useViewNavigationHistory.ts L482-L495](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/app/modules/workspace-shell/composables/useViewNavigationHistory.ts#L482-L495) |
| A11 | [navigate-forward](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/packages/contracts/readerCommands.ts#L122) | M14 | Restore the next history entry, branch on a new navigation and prevent cross-tab leakage |
| A12 | [ocr](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/packages/contracts/readerCommands.ts#L128) | M20 | Apply the chosen language order to a selected range, read hidden text back and undo |
| A13 | [open-file](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/packages/contracts/readerCommands.ts#L134) | M11 | Use native picker and OS association, cancel and keep the prior session, handle a damaged input |
| A14 | [optimize-pdf-for-interaction](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/packages/contracts/readerCommands.ts#L140) | M18 | Verify chosen mode, compare actual file size and reopen a valid copy without losing the source |
| A15 | [page-navigation](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/packages/contracts/readerCommands.ts#L146) | M15 | Type printed label or ordinal, test boundaries, input caret and keyboard acceptance |
| A16 | [print](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/packages/contracts/readerCommands.ts#L152) | M22 | Check selected range, pending annotation, dialog result and actual printed placement |
| A17 | [print-current-page](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/packages/contracts/readerCommands.ts#L158) | M22 | Confirm the visible physical page when the printed label in a spread is ambiguous |
| A18 | [quick-note](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/packages/contracts/readerCommands.ts#L164) | M17 | Place at the intended page coordinate, edit with IME, move between views, save and reopen |
| A19 | [redo](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/packages/contracts/readerCommands.ts#L170) | M13 | Keep local text history separate, replay the semantic edit once across linked views |
| A20 | [save](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/packages/contracts/readerCommands.ts#L176) | M12 | Dirty edit followed by external modification, refuse safely and expose any retained original |
| A21 | [save-as](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/packages/contracts/readerCommands.ts#L182) | M12 | Change target through picker, cancel without losing edit, preserve protected-original constraints |
| A22 | [scan-cleanup](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/packages/contracts/readerCommands.ts#L188) | M21 | Detect, manually adjust a crop, review, cancel or publish, reopen matched leaves and verify tone |
| A23 | [settings](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/packages/contracts/readerCommands.ts#L194) | M11 | Open over a populated workspace, change locale, preserve draft and restore focus |
| A24 | [text-select](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/packages/contracts/readerCommands.ts#L200) | M16 | Drag across a rotated line containing marks, copy exact original string and preserve scroll |
| A25 | [toggle-text-review](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/packages/contracts/readerCommands.ts#L206) | M20 | Compare OCR text and page, retain or cancel edits, export from the chosen revision |
| A26 | [toggle-sidebar](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/packages/contracts/readerCommands.ts#L212) | M14 | Hide and reopen while searching, preserve query, selected item and view anchor |
| A27 | [undo](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/packages/contracts/readerCommands.ts#L218) | M13 | Reverse the latest intended transaction with focused-input and post-save variants |
| A28 | [view-mode](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/packages/contracts/readerCommands.ts#L224) | M15 | Exercise single and facing layouts with odd page count and cover alignment |
| A29 | [zoom](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/packages/contracts/readerCommands.ts#L230) | M15 | Wheel, shortcut and numeric changes around a fixed point, reverse before final raster arrives |

### Keyboard defaults

Snapshot of `app/constants/shortcuts.ts`. A shortcut may also be constrained by the current context. Verify system menus, shortcuts not defined in this constant, edit controls and layout-specific aliases separately. The minus character and the arrow glyphs are display values. Test the real key codes.

| Binding | Windows / Linux | macOS | Explicit desktop flag |
|---|---|---|---|
| [openFile](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/app/constants/shortcuts.ts#L23) | Ctrl + O | Cmd + O | No |
| [save](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/app/constants/shortcuts.ts#L28) | Ctrl + S | Cmd + S | No |
| [saveAs](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/app/constants/shortcuts.ts#L33) | Ctrl + Shift + S | Cmd + Shift + S | No |
| [print](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/app/constants/shortcuts.ts#L38) | Ctrl + P | Cmd + P | No |
| [toggleSidebar](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/app/constants/shortcuts.ts#L42) | Ctrl + B | Cmd + B | No |
| [search](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/app/constants/shortcuts.ts#L46) | Ctrl + F | Cmd + F | No |
| [navigateBack](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/app/constants/shortcuts.ts#L51) | Alt + ← | Cmd + [ | Yes |
| [navigateForward](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/app/constants/shortcuts.ts#L61) | Alt + → | Cmd + ] | Yes |
| [undo](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/app/constants/shortcuts.ts#L71) | Ctrl + Z | Cmd + Z | No |
| [redo](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/app/constants/shortcuts.ts#L75) | Ctrl + Y | Cmd + Shift + Z | No |
| [exportDocx](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/app/constants/shortcuts.ts#L83) | Ctrl + Shift + E | Cmd + Shift + E | No |
| [insertImageFromFile](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/app/constants/shortcuts.ts#L87) | Ctrl + Shift + I | Cmd + Shift + I | No |
| [pasteImageFromClipboard](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/app/constants/shortcuts.ts#L91) | Ctrl + Shift + V | Cmd + Shift + V | No |
| [fitWidth](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/app/constants/shortcuts.ts#L95) | Ctrl + 1 | Cmd + 1 | No |
| [fitHeight](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/app/constants/shortcuts.ts#L100) | Ctrl + 2 | Cmd + 2 | No |
| [zoomIn](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/app/constants/shortcuts.ts#L105) | Ctrl + = | Cmd + = | No |
| [zoomOut](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/app/constants/shortcuts.ts#L110) | Ctrl + − | Cmd + − | No |
| [actualSize](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/app/constants/shortcuts.ts#L115) | Ctrl + 0 | Cmd + 0 | No |
| [cut](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/app/constants/shortcuts.ts#L120) | Ctrl + X | Cmd + X | No |
| [copy](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/app/constants/shortcuts.ts#L125) | Ctrl + C | Cmd + C | No |
| [paste](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/app/constants/shortcuts.ts#L130) | Ctrl + V | Cmd + V | No |
| [selectAll](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/app/constants/shortcuts.ts#L135) | Ctrl + A | Cmd + A | No |
| [newPaneRight](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/app/constants/shortcuts.ts#L140) | Ctrl + Backslash | Cmd + Backslash | No |

## Appendix B. Engine and boundary inventory

### Rust jobs

These are the desktop variants of the pinned job enum. Keep the input, lifecycle, error and result obligations even when there is no TypeScript transport. Retain the existing engine to avoid duplicating the writer. Descriptions below identify tests for a successor. A method reaching a job does not give arbitrary clients permission to run it.

| Job | Reconcile in | Required distinction |
|---|---|---|
| [DjvuToPdf](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/native/evb-engine/src/protocol.rs#L27) | M22 | Conversion mode, source DPI, bookmarks, component authorization, output cap, source-text disclosure |
| [DjvuRead](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/native/evb-engine/src/protocol.rs#L29) | M06 | Range access, document metadata, one-based page, text zones and indirect resolution. New viewer sessions and rectangular raw pixels require the section 5.4 adapter. |
| [Fingerprint](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/native/evb-engine/src/protocol.rs#L30) | M12 | Immutable input identity and mutation invalidation across copy and resume |
| [Ocr](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/native/evb-engine/src/protocol.rs#L31) | M20 | Ordered verified models, work selection, progress, checkpoint, hidden text and confidence |
| [Optimize](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/native/evb-engine/src/protocol.rs#L32) | M18 | Candidate inspection versus accepted output, dimensions, validation and smaller-copy decision |
| [PdfOperation](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/native/evb-engine/src/protocol.rs#L33) | M04 | File operation inventory below, operation-specific payload validation and effect scopes |
| [ScanDetect](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/native/evb-engine/src/protocol.rs#L34) | M21 | Review record ownership, cancellation and unresolved margins, no premature publication |
| [ScanConvert](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/native/evb-engine/src/protocol.rs#L35) | M21 | Calibrate, preview and final effect distinguished, placement and tonal checks |
| [PdfStructure](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/native/evb-engine/src/protocol.rs#L36) | M18 | Transaction, page map, destination preservation and undo |
| [Search](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/native/evb-engine/src/protocol.rs#L38) | M16 | Index identity and budgets, query options and cancellation, projected source hits |
| [ImagesToPdf](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/native/evb-engine/src/protocol.rs#L39) | M18 | Order, DPI, orientation, compression policy, multipage sources, safe combined destination |
| [ImageExport](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/native/evb-engine/src/protocol.rs#L40) | M22 | Channel format, pages, range, multipage TIFF, snapshot and cancellation |

### PDF file operations

Every enum variant at the pin is assigned to a review group. These are internal Rust names. The wire uses camel case. Several operations serve multiple screens. Confirm actual reachability and retain internal operations needed by later jobs even if direct UI invocation is absent.

**M04, M05, M15** · Page numbering and revision, crop and slice options, byte limits, one invalid image declines safely, large page geometry streams incrementally.

[ReadViewerData](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/native/pdf-page-ops/src/file_request.rs#L35) · [ReadViewerSlice](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/native/pdf-page-ops/src/file_request.rs#L36) · [ReadPageDisplayList](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/native/pdf-page-ops/src/file_request.rs#L33) · [DecodePageImageFile](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/native/pdf-page-ops/src/file_request.rs#L34) · [RenderPageTile](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/native/pdf-page-ops/src/file_request.rs#L38) · [GetPageGeometry](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/native/pdf-page-ops/src/file_request.rs#L40) · [ReadPageSizes](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/native/pdf-page-ops/src/file_request.rs#L44) · [ReadPageSizesSidecar](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/native/pdf-page-ops/src/file_request.rs#L20)

**M12, M13, M17** · Projection, identity, append eligibility and readback agree with persisted bytes. Text appearance covers intended glyphs.

[TextBoxAppearance](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/native/pdf-page-ops/src/file_request.rs#L14) · [SaveMutations](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/native/pdf-page-ops/src/file_request.rs#L15) · [SaveMutationsReported](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/native/pdf-page-ops/src/file_request.rs#L16) · [ParseAnnotationsToSink](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/native/pdf-page-ops/src/file_request.rs#L18) · [AnnotationNameIndex](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/native/pdf-page-ops/src/file_request.rs#L19) · [EmbeddedShapeIndex](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/native/pdf-page-ops/src/file_request.rs#L27) · [AppendAdmission](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/native/pdf-page-ops/src/file_request.rs#L45)

**M12, M18** · Keep signed and encrypted sources intact. Read catalog quietly, distinguish opening repair from destructive publication, validate the exact byte range.

[DecryptFile](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/native/pdf-page-ops/src/file_request.rs#L21) · [RepairPageTreeFile](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/native/pdf-page-ops/src/file_request.rs#L30) · [ReadCatalog](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/native/pdf-page-ops/src/file_request.rs#L41) · [Conformance](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/native/pdf-page-ops/src/file_request.rs#L42) · [Sha256SourceFile](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/native/pdf-page-ops/src/file_request.rs#L49)

**M18** · Check surviving references, labels, page maps and selection in an independent reader, then exercise undo and cancellation.

[CropFile](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/native/pdf-page-ops/src/file_request.rs#L28) · [RemoveCropFile](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/native/pdf-page-ops/src/file_request.rs#L29) · [SplitPagesFile](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/native/pdf-page-ops/src/file_request.rs#L24) · [DeletePages](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/native/pdf-page-ops/src/file_request.rs#L50) · [ExtractPages](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/native/pdf-page-ops/src/file_request.rs#L51) · [ReorderPages](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/native/pdf-page-ops/src/file_request.rs#L52) · [InsertPages](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/native/pdf-page-ops/src/file_request.rs#L53) · [MergePages](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/native/pdf-page-ops/src/file_request.rs#L54)

**M18, M21** · Color, alpha, masks and structural metadata preserved where required. Explicit lossy settings and output admission verified.

[RecompressImagesFile](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/native/pdf-page-ops/src/file_request.rs#L22) · [ReplacePageImagesFile](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/native/pdf-page-ops/src/file_request.rs#L23) · [ExtractMrcLayerFile](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/native/pdf-page-ops/src/file_request.rs#L31) · [ExtractMrcDecodedFile](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/native/pdf-page-ops/src/file_request.rs#L39) · [ClassifyPageImages](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/native/pdf-page-ops/src/file_request.rs#L47) · [InspectPdfOptimize](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/native/pdf-page-ops/src/file_request.rs#L48)

**M20, M21** · Verify structured OCR, visibility and mapping. Inspect published bytes, retain useful layers and original geometry.

[OcrTextLayer](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/native/pdf-page-ops/src/file_request.rs#L17) · [OcrTextVisibility](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/native/pdf-page-ops/src/file_request.rs#L43) · [OverlayTextFile](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/native/pdf-page-ops/src/file_request.rs#L25) · [InspectScanCleanupPdfFile](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/native/pdf-page-ops/src/file_request.rs#L46) · [RenderScanCleanupRasterFile](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/native/pdf-page-ops/src/file_request.rs#L32)

**M22** · Physical page selection, paper and spread geometry, annotations, cancellation, validated pre-dialog output and native handoff.

[PrintLayoutFile](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/native/pdf-page-ops/src/file_request.rs#L26)

### Host capability review

The following source inventory identifies platform contracts to reconcile at the trust boundary. It is intentionally independent of the Rust enum. Closing an IPC method requires documenting both its application effect and the permission, lifecycle and validation previously supplied by the host.

| Contract | Stage | Review question |
|---|---|---|
| [agentPlatformFeature.ts](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/packages/contracts/agentPlatformFeature.ts) | M23 | Which scopes, opt-ins, jobs and cancellation rules restrict this caller? |
| [djvuPlatformFeature.ts](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/packages/contracts/djvuPlatformFeature.ts) | M06, M22 | Who grants sibling access and owns conversion, progress, export and preview leases? |
| [documentsPlatformFeature.ts](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/packages/contracts/documentsPlatformFeature.ts) | M04, M12–M18 | Which sender may read or write each snapshot, open a picker, retain a revision, publish or print? |
| [hostPlatformFeature.ts](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/packages/contracts/hostPlatformFeature.ts) | M11 | Which lifecycle, startup and activation operations must run on the OS thread? |
| [imageExportPlatformFeature.ts](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/packages/contracts/imageExportPlatformFeature.ts) | M22 | Who selects the snapshot, resolves collisions, acknowledges each result and releases scratch? |
| [ocrPlatformFeature.ts](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/packages/contracts/ocrPlatformFeature.ts) | M20 | How are model downloads, restart and job ownership kept separate from the active tab? |
| [pageOpsPlatformFeature.ts](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/packages/contracts/pageOpsPlatformFeature.ts) | M18 | How are page lists, mutation authorization, history and invalidation propagated? |
| [scanCleanupPlatformFeature.ts](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/packages/contracts/scan-cleanup/scanCleanupPlatformFeature.ts) | M21 | Which detection and review revisions may produce previews and final output? |
| [searchPlatformFeature.ts](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/packages/contracts/searchPlatformFeature.ts) | M16 | How do index generation and stale query cancellation work across views? |
| [settingsPlatformFeature.ts](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/packages/contracts/settingsPlatformFeature.ts) | M11, M12 | Which values can be shared, migrated, quarantined or kept only in a secure store? |
| [shellPlatformFeature.ts](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/packages/contracts/shellPlatformFeature.ts) | M11, M22 | Which OS requests require user activation or restricted paths and schemes? |
| [systemPlatformFeature.ts](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/packages/contracts/systemPlatformFeature.ts) | M03, M19 | Which hardware and diagnostic signals drive policy, and how does unavailable data behave? |
| [updatesPlatformFeature.ts](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/packages/contracts/updatesPlatformFeature.ts) | M26 | How is platform eligibility, current channel and installer ownership determined? |
| [windowTabsPlatformFeature.ts](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/packages/contracts/windowTabsPlatformFeature.ts) | M14 | What confirms a unique handover, cancellation and recovery after owner failure? |

## Appendix C. Reproducible fixture manifest

All hashes in this table are SHA-256 of the exact tracked blob at BASE. For encoded fixtures the digest identifies the encoded file. Decode into private scratch using the existing fixture helper and record the input digest separately. Work on disposable copies. A link can point to a binary that needs downloading through GitHub. Verify expected extraction and validity independently for each fixture.

**P06 recipe verified locally with DjVuLibre 3.5.29.** Both the intact indirect book and searchable bundled book contain `djvuwin` only on page 1 and no outline. Use the separate three-page outline fixture below. To produce a later-page target, copy the two pinned indirect components into disposable storage and run `djvm -c later.djvu high-dpi.djvu low-dpi.djvu`. The derived book was 1,144 bytes, SHA-256 `84ed6800951e332b453c93101aebdd969c1fd562cabe3ccd2cb885063d0fdac2`. With `djvused later.djvu -e 'select 1; print-txt; select 2; print-txt'` the first page had no text and the second had one word zone (0,0)–(200,30) on a 640×480 page. Recheck the sequence if tooling changes. These are fixture checks. EVB search navigation still needs execution.

| Fixture | Bytes | SHA-256 | Intended test |
|---|---:|---|---|
| [noldeke-1880-raw-scan.pdf](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/landing/recorder/documents/noldeke-1880-raw-scan.pdf) | 1,115,445 | `9ff191ef66b863760e6fe95c45971cca20818b2da89175d32a415ed008d3017b` | P02, R02/R15 transport and legibility |
| [reckendorf-1895-scan-2-pages.pdf](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/fixtures/electron/scans/reckendorf-1895-scan-2-pages.pdf) | 229,887 | `8b6d65afbe68aec282895976245311402fad92255e00092aa35bfec7403301df` | P03, mixed German and Arabic scanned spread samples |
| [reckendorf-1895-scan-1-page.pdf](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/fixtures/electron/scans/reckendorf-1895-scan-1-page.pdf) | 117,826 | `195d0276660ec5e736c9185ec2d7d35ef7aa3926a8dcc17297944b846369dc18` | P03, small one-page raster control |
| [optimize-typeset-photo.pdf](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/fixtures/optimize-typeset-photo.pdf) | 382,426 | `e5d9403113c708f88b97953ee39ceab8e74dea7ee5f874eb3226b42f81cb5ebc` | P04, control with compressible areas and image content |
| [eusebius-syriac-1898-80-pages.djvu](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/fixtures/electron/djvu-fixtures/eusebius-syriac-1898-80-pages.djvu) | 1,635,789 | `3b6921b03219be852b4785beabf622bf37be2156c079e00351fdbf0e81bcd763` | P05, deep jump, high-DPI bitonal, no inferred text |
| [index.djvu](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/fixtures/djvu/sources/indirect/index.djvu) | 55 | `d31497b1d27106948466636ce07522e6df63cc61df3bfc27df997b8598827a96` | P06, open together with the two following siblings |
| [low-dpi.djvu](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/fixtures/djvu/sources/indirect/low-dpi.djvu) | 884 | `39c5f673f50607558aa9cd84f60ce2fac3119690a4d629ebce7bbc047c794a2c` | Authorized component, first page |
| [high-dpi.djvu](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/fixtures/djvu/sources/indirect/high-dpi.djvu) | 200 | `5ff47d02c49ecd4e78ee09bf5bf0dc660614b9cdb8b98c422793f43200c1f4a1` | Authorized component, second page |
| [searchable-mixed-dpi.djvu](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/fixtures/djvu/sources/searchable-mixed-dpi.djvu) | 1,144 | `55f384a1167c05a9a805077fd3991e5f1b3d4e4a675b050fc729718322cffb53` | P06, text and zone alignment |
| [bookmark-component-ids.djvu](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/fixtures/djvu/sources/bookmark-component-ids.djvu) | 498 | `e6e9a3f5f3694babba647d5507ef812cd8583424227646ea6537153b9d546f1d` | P06, select the second component bookmark targeting `#p0002.djvu` and verify page 2. |
| [layered.djvu](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/fixtures/djvu/sources/layered.djvu) | 708 | `fd8e56a669ef38e08aebf06410f2d58d2e25568dc0be11ce06244237905bfaf2` | Layer decode and rectangle memory |
| [bitonal-faint-pencil.djvu](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/fixtures/djvu/sources/bitonal-faint-pencil.djvu) | 1,564 | `a13e458370a0ed2959c3a522acadde534072df66ca4973a7462e2dd7fc417e81` | Retain light strokes and edges |
| [color-text-stamps-maps.djvu](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/fixtures/djvu/sources/color-text-stamps-maps.djvu) | 106,725 | `4e2479362fbd7fca91dc25e33ece50ec448321638d7c66f4ff7222d0e3399692` | Layer colours, stamps and fine edges |
| [huge-page.djvu](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/fixtures/djvu/sources/huge-page.djvu) | 206,335 | `a220bc2713fc420e2b3eb38fe5f817d7b26e93eb1971846a8c8c440aac0363d8` | Bounded handling at extreme dimensions |
| [corrupt-truncated.djvu](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/fixtures/djvu/sources/corrupt-truncated.djvu) | 96 | `811ea065c5e8f610e0931a30cf6730f17413800bdd0e5daab7da4eaf04ad3d8a` | Invalid input must not disturb active work |
| [saved-rtl-ocr.pdf](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/fixtures/browser/rtl-ocr/saved-rtl-ocr.pdf) | 64,234 | `655a803aaa0c534c22455fcce5ed1f54679c76c1b2389824ed97786589c11994` | P09, extracted OCR coordinates and marked text |
| [foreign-rtl.pdf](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/fixtures/browser/search/foreign-rtl.pdf) | 48,954 | `08d78dc55fa2521259573b100843dfd4c11ddea4a8c3e4d3875ff9816ed91663` | Imported RTL order and range projection |
| [mixed-vertical.pdf](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/fixtures/browser/search/mixed-vertical.pdf) | 1,455 | `236ee2d70a96db39b4cbc96d2c5e4df87c3417d8cd94bb371329e3215eccfefb` | Vertical glyph hit test and rotations |
| [tagged-prose-table.pdf](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/fixtures/pdf-text/tagged-prose-table.pdf) | 4,766 | `6d161d34a18e1ec6dcd0848e1e91f4b2323b88b7ea42926cc26864ead0247e78` | AT02, reading order, table semantics |
| [missale-1835-urbanus.jpg](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/fixtures/electron/latin-ligatures/missale-1835-urbanus.jpg) | 769,767 | `9afd4af1d912bc6a93261fd9c24091fd7ce305cac4322571ede038aff897d004` | Early Latin print, compare to next transcript |
| [missale-1835-urbanus.gt.txt](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/fixtures/electron/latin-ligatures/missale-1835-urbanus.gt.txt) | 1,569 | `cbf683c7e4d13dc834ac210a8180471547745898f0b79732d4c688bbd67a2d53` | Reference transcript including historical forms |
| [freetext-lifecycle-test.pdf](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/fixtures/electron/freetext-lifecycle-test.pdf) | 2,363 | `86b75f75582c95dab1f889a1db2324420f1ea8ba5e0f49b6c3ecdf14a9896fcf` | ED03 and saved edit lifecycle |
| [reader-highlight-replies.pdf](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/fixtures/electron/reader-highlight-replies.pdf) | 3,049 | `b64cbaa63edfb9382df6d94f4ae093755748176fc642efbaa6f87b181adcccdb` | ED02 and ED06, external reply graph |
| [forms.pdf](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/fixtures/electron/pdf-preservation/forms.pdf) | 3,647 | `f156fa3552ba61d3b4982ed67bbb79de17b216f3493931eaf88d7327856e8e49` | ED08, preserve unrelated form fields |
| [layers-and-tags.pdf](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/fixtures/electron/pdf-preservation/layers-and-tags.pdf) | 45,793 | `a4251fd4e0e5bcde3ab1e2b6b4bc3bd62dffd6283afce0d7ab55281b692d1cb3` | Document structure and layer visibility |
| [shared-field.pdf](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/fixtures/electron/pdf-preservation/shared-field.pdf) | 3,456 | `9e9a6dbdf3c4c993a6696eb212f60b9fde82b554704d2275057902fd2c17f43a` | Shared field references after page operations |
| [signed.pdf](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/fixtures/electron/pdf-preservation/signed.pdf) | 17,175 | `02d1c5a85a045892ff9e8a902bb53e7f427b113265d5e29d079a45f0bba3bfb7` | Protected origin, rename and alias refusal |
| [tagged.pdf](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/fixtures/electron/pdf-preservation/tagged.pdf) | 1,721 | `7edbc0c3fb271ef26d7e6a405ae063b702a32b6c3e96c77e94e509c6909f86a0` | Structural edit with tags |
| [password-protected.pdf.b64](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/fixtures/electron/password-protected.pdf.b64) | 2,357 | `2e96497a248cf07d443b1877cae110c3af1b889caa5b5525390f9db2880850aa` | Protected opening and cancellation |
| [synthetic-annotation-interoperability.pdf](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/fixtures/electron/interop/synthetic-annotation-interoperability.pdf) | 8,126 | `ef11566db8d123ab0c2af16d13958fafc4bba716c0b5d1ad61757362f8a59597` | Independent appearance and object readback |
| [semitic.pdf](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/fixtures/electron/interop/print-semitic/semitic.pdf) | 48,627 | `8ecd14cd48d319618d1515315ad8e11140c3bb3104fcb7fd01d1ab8b4a5bdb74` | Print and font shaping comparison |
| [syriac-punctuation.pdf](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/fixtures/electron/interop/print-semitic/syriac-punctuation.pdf) | 7,608 | `0bdf740fe529917c58bd48615f9cd1a7ff6a14c7b2e657b739371aff76665da8` | Punctuation placement at export and print |
| [jp2-rgb-scan.jp2.b64](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/fixtures/electron/jp2-rgb-scan.jp2.b64) | 757 | `2d2ad5e2dc48238154ee0aac3ed08c1e0bcd80518db006dda54433081254912a` | Supported JPEG 2000 import and preservation |
| [healthy.pdf](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/native/pdf-page-ops/tests/fixtures/damaged-recovery/healthy.pdf) | 934 | `3184d46338e124704c3e00014db2a9785fea3189a774b020cba94ab2de5efba9` | Valid negative control for repair |
| [invalid-fields.pdf](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/native/pdf-page-ops/tests/fixtures/damaged-recovery/invalid-fields.pdf) | 1,155 | `9803642c1c1013a53a8aa2570288f8948201aff7c3a7d62fe40bd8ae39f71df4` | Repair and refusal paths |
| [object-identity.pdf](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/native/pdf-page-ops/tests/fixtures/damaged-recovery/object-identity.pdf) | 935 | `ba28755a9e31c1a7c40720bd01f334860703f2ec781b18ae74fc6728d68ca780` | Preservation of references during recovery |
| [ocr-quality-corpus.json](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/scripts/fixtures/ocr-quality-corpus.json) | 1,403 | `ad6cb92f9fd2285ec32d6ed23ff38596f562abe287e8f38232b764577c1f77d9` | Required evaluation definition, acquire referenced assets separately |

**Additional required material.** The local large-file lane can fall back to a generated sparse PDF. Label that result accordingly. A sparse offset test does not measure random-access cost or compression on a real annotated monograph. Follow [the large-file fixture policy](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/fixtures/electron/large-pdf-fixtures/README.md). Record corpus coverage, exclusions, provenance, permissions, size, hash, generator version/seed and expected invariants for every additional private or generated case. The binary collection is not embedded in this ledger.

**Early print.** Keep the long s in recognized text while matching normalized search where supported. Verify `festum` finds `feſtum`, compare æ, œ and ct, and record additional model download and first-pass time apart from normal operation. Test the desktop model-delivery behaviour of section 11.1 item 1 separately from any optional early-print model. The supported-language inventory and quality statistics have distinct denominators.

## Appendix D. Acceptance crosswalk at the source pin

### D1. Native integration files

Treat each linked suite as a starting point. Read its platform conditions, fixture resolution, mocks, skipped branches and actual assertions before claiming coverage. For an engine-only assertion retain a native operation test. For a user effect require runtime evidence as well.

- [desktopDjvuRead.test.ts](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/integration/native/desktopDjvuRead.test.ts)
- [desktopImageCombineEngine.test.ts](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/integration/native/desktopImageCombineEngine.test.ts)
- [desktopPageSizeStreaming.test.ts](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/integration/native/desktopPageSizeStreaming.test.ts)
- [desktopPdfEngineOperations.test.ts](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/integration/native/desktopPdfEngineOperations.test.ts)
- [desktopPdfLargeFileEngine.test.ts](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/integration/native/desktopPdfLargeFileEngine.test.ts)
- [desktopPdfRasterEngine.test.ts](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/integration/native/desktopPdfRasterEngine.test.ts)
- [desktopPdfStructureContract.test.ts](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/integration/native/desktopPdfStructureContract.test.ts)
- [desktopRasterExportEngine.test.ts](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/integration/native/desktopRasterExportEngine.test.ts)
- [desktopSearchIndex.test.ts](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/integration/native/desktopSearchIndex.test.ts)
- [desktopSearchSemanticsParity.test.ts](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/integration/native/desktopSearchSemanticsParity.test.ts)
- [desktopViewerDataAndLabels.test.ts](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/integration/native/desktopViewerDataAndLabels.test.ts)
- [imageExportHiddenElectron.test.ts](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/integration/native/imageExportHiddenElectron.test.ts)
- [nativeBookmarkContinuation.test.ts](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/integration/native/nativeBookmarkContinuation.test.ts)
- [nativePdfSave.test.ts](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/integration/native/nativePdfSave.test.ts)
- [nativePdfSearch.test.ts](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/integration/native/nativePdfSearch.test.ts)
- [nativePdfText.test.ts](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/integration/native/nativePdfText.test.ts)
- [nativePlacedImageLifecycle.test.ts](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/integration/native/nativePlacedImageLifecycle.test.ts)
- [nativeSearchWordBoxes.test.ts](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/integration/native/nativeSearchWordBoxes.test.ts)
- [ocrOutputContract.test.ts](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/integration/native/ocrOutputContract.test.ts)
- [ocrRasterCutoverHiddenElectron.test.ts](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/integration/native/ocrRasterCutoverHiddenElectron.test.ts)
- [ocrTextLayerReaders.test.ts](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/integration/native/ocrTextLayerReaders.test.ts)
- [optimizePdfRasterCutoverHiddenElectron.test.ts](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/integration/native/optimizePdfRasterCutoverHiddenElectron.test.ts)
- [pdfOptimization.test.ts](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/integration/native/pdfOptimization.test.ts)
- [pdfPageCountParity.test.ts](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/integration/native/pdfPageCountParity.test.ts)
- [pdfimagesReplacementParity.test.ts](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/integration/native/pdfimagesReplacementParity.test.ts)
- [popplerUserUnitCropBoxGeometry.test.ts](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/integration/native/popplerUserUnitCropBoxGeometry.test.ts)
- [printRasterFallbackHiddenElectron.test.ts](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/integration/native/printRasterFallbackHiddenElectron.test.ts)
- [signedOriginalOpenSafety.test.ts](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/integration/native/signedOriginalOpenSafety.test.ts)
- [windowsAtomicPdfReplacement.test.ts](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/integration/native/windowsAtomicPdfReplacement.test.ts)

### D2. Cross-cutting controls easily missed by a viewport rewrite

| Owner or boundary | Selected source tests | What to preserve |
|---|---|---|
| M03, M19 | [processDeathRecovery](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/unit/electron/processDeathRecovery.test.ts), [unhandledRejectionRecovery](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/unit/electron/unhandledRejectionRecovery.test.ts), [hostMemoryPressureMonitor](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/unit/electron/hostMemoryPressureMonitor.test.ts), [jobBrokerParkedMemory](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/unit/electron/jobBrokerParkedMemory.test.ts) | Pressure and repeated failure handling, recovery entry and worker resource accounting |
| M11, M14 | [menuPerWindowState](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/unit/electron/menuPerWindowState.test.ts), [windowTabTransfer](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/unit/electron/windowTabTransfer.test.ts), [windowCloseHandshake](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/unit/electron/windowCloseHandshake.test.ts), [openInputPaths](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/unit/electron/openInputPaths.test.ts), [documentsOpenRecent](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/unit/electron/documentsOpenRecent.test.ts) | Focused target, pending transfer, OS activation, close acknowledgement and recent routing |
| M12, M13 | [documentStore](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/unit/electron/documentStore.test.ts), [workingCopySave](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/unit/electron/workingCopySave.test.ts), [originalPathMutationLock](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/unit/electron/originalPathMutationLock.test.ts), [signedOriginalOpenSafety](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/unit/electron/signedOriginalOpenSafety.test.ts), [signedOriginalRecovery](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/unit/electron/signedOriginalRecovery.test.ts) | Store state, conflict result, alias locking, protected originals in recovery |
| M12, M26 | [atomicReplace](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/unit/electron/atomicReplace.test.ts), [atomicReplaceRealFilesystem](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/unit/electron/atomicReplaceRealFilesystem.test.ts), [settingsQuarantine](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/unit/electron/settingsQuarantine.test.ts), [settingsSingleFlight](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/unit/electron/settingsSingleFlight.test.ts) | Real filesystem semantics, recoverability and settings serialization |
| M14, M19 | [shutdownCoordinator](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/unit/electron/shutdownCoordinator.test.ts), [requestShutdownSaveFlush](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/unit/electron/requestShutdownSaveFlush.test.ts), [engineCheckpoints](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/unit/electron/engineCheckpoints.test.ts), [commandCancellationScope](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/unit/electron/commandCancellationScope.test.ts) | Preservation before teardown, durable resume and cancellation propagation |
| M20, M22 | [docxExportStream](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/unit/electron/docxExportStream.test.ts), [docxExportStreamCommitRace](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/unit/electron/docxExportStreamCommitRace.test.ts), [imageExportPinnedSource](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/unit/electron/imageExportPinnedSource.test.ts), [printHandoffRasterCutover](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/unit/electron/printHandoffRasterCutover.test.ts), [printPreDialogLayoutReport](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/unit/electron/printPreDialogLayoutReport.test.ts) | Export authority, source pinning, image and print admission and commit boundary |
| M23 | [agentAssistantOptIn](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/unit/electron/agentAssistantOptIn.test.ts), [assistantMcpSessionScope](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/unit/electron/assistantMcpSessionScope.test.ts), [assistantScopedToolCancellation](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/unit/electron/assistantScopedToolCancellation.test.ts), [assistantProbeShutdown](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/unit/electron/assistantProbeShutdown.test.ts) | Independent opt-in, one scoped session, cancellation and no orphan provider |
| M23 | [agentMcpHttpHandler](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/unit/electron/agentMcpHttpHandler.test.ts), [agentMcpIntegration](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/unit/electron/agentMcpIntegration.test.ts), [agentMcpProxy](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/unit/electron/agentMcpProxy.test.ts), [agentMcpServer](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/unit/electron/agentMcpServer.test.ts), [agentWorkspaceBridge](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/unit/electron/agentWorkspaceBridge.test.ts), [localMcpTokenStore](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/unit/electron/localMcpTokenStore.test.ts) | Authentication, transport, legacy registration, dispatch and token handling |
| M23, M24 | [settingsDiagnosticsConsent](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/unit/electron/settingsDiagnosticsConsent.test.ts), [windowSecurity](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/unit/electron/windowSecurity.test.ts), [claudeAgentSdkAssistant](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/unit/electron/claudeAgentSdkAssistant.test.ts), [codexProcessLaunch](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/unit/electron/codexProcessLaunch.test.ts) | Consent, host boundaries, SDK and subprocess assumptions |
| M26, M29 | [updateHealthMarker](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/unit/electron/updateHealthMarker.test.ts), [updates](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/unit/electron/updates.test.ts), [checkMacShipItInstallInProgress](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/unit/electron/checkMacShipItInstallInProgress.test.ts) | Eligibility, suppression and install handoff |

### D3. Desktop end-to-end scenario ledger

**Computed registration control.** Keep the original 187 declaration IDs stable. Two additional cases come from [drawShapeLifecycle.e2e.test.ts L1529-L1535](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/drawing/drawShapeLifecycle.e2e.test.ts#L1529-L1535). INK1 deletes one of three saved strokes immediately, INK2 does it after reopen. At M17, M27 and M30 check remaining count, deleted identity and absent visible ink at the old points using [drawShapeLifecycle.e2e.test.ts L1258-L1283](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/drawing/drawShapeLifecycle.e2e.test.ts#L1258-L1283). Neither counts alone nor a green list of literal titles closes these cases. E124 demonstrates no loss but permits two save timings. E129 alone cannot demonstrate Windows post-commit recovery.

This register lists the pinned repository's Electron end-to-end files with their directly declared Vitest test titles. Use it as a **porting inventory**. No candidate tests have run. Test names are quoted as written and may use historical terminology. Each ID identifies a declaration at this pin. A declaration may expand to many cases. Parameterized cases, indirect helpers, conditional registrations, skips, setup requirements and platform restrictions must be examined in the linked source. An item covering several behaviours may need several native witnesses. Never discard an independent file or OS assertion because an internal test also passed.

Use each source link as the baseline. Record candidate test ID, exact native fixture, input path, final independent assertion, evidence level, host, result and retained failure sample. Keep a disposition for every source file even where the original uses Electron-specific hooks. A menu entry, an engine unit test and an installed-platform test answer different questions.

The static inventory covers **72 files and 187 directly named test declarations**. Extraction used the TypeScript syntax tree and recognized literal and template titles on direct it/test expressions, including parameterized call sites. It does not expand test data or count tests declared in external helpers.


#### Annotations · M08, M13, M17, M20

**[annotations/interopVpsAcceptance](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/annotations/interopVpsAcceptance.e2e.test.ts)**

- [ ] [E001](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/annotations/interopVpsAcceptance.e2e.test.ts#L198) imports, edits, saves, independently renders, and reopens the committed corpus twice
- [ ] [E002](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/annotations/interopVpsAcceptance.e2e.test.ts#L246) opens a generated encrypted corpus input and saves a password-free output
- [ ] [E003](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/annotations/interopVpsAcceptance.e2e.test.ts#L328) explains an oversized imported identity without losing dirty edits or saved bytes
- [ ] [E004](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/annotations/interopVpsAcceptance.e2e.test.ts#L381) imports cross-page replies under their parents and keeps them after save and reopen

**[annotations/ocrJourney](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/annotations/ocrJourney.e2e.test.ts)**

- [ ] [E005](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/annotations/ocrJourney.e2e.test.ts#L476) preserves an accepted note through OCR cancel, crash recovery, resumed OCR and Save
- [ ] [E006](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/annotations/ocrJourney.e2e.test.ts#L595) keeps accepted bookmark and page-label edits through OCR, on screen and in the saved file
- [ ] [E007](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/annotations/ocrJourney.e2e.test.ts#L627) selects OCR text on its scanned ink and saves the text layer
- [ ] [E008](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/annotations/ocrJourney.e2e.test.ts#L651) retains untouched remote, launch and named outline intent through OCR and Save
- [ ] [E009](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/annotations/ocrJourney.e2e.test.ts#L752) review-b6zk preserves a label accepted during background OCR
- [ ] [E010](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/annotations/ocrJourney.e2e.test.ts#L827) review-b6yh preserves accepted metadata after OCR Save Undo Save
- [ ] [E011](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/annotations/ocrJourney.e2e.test.ts#L874) by default recognizes every scanned page, replaces its hidden OCR and keeps born-digital text
- [ ] [E012](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/annotations/ocrJourney.e2e.test.ts#L922) recognizes scanned pages that carry a painted page number or sparse vector overlay without duplicating painted text
- [ ] [E013](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/annotations/ocrJourney.e2e.test.ts#L948) keeps the hidden text of a page OCR reads without words and tells the user why nothing changed
- [ ] [E014](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/annotations/ocrJourney.e2e.test.ts#L985) leaves no OCR dialog over New Tab when the final document closes during OCR
- [ ] [E015](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/annotations/ocrJourney.e2e.test.ts#L1084) supports 4-language Primary-aware selection, promotion, diacritic-insensitive search, text layer and DOCX export

**[annotations/ocrSelectionGeometry](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/annotations/ocrSelectionGeometry.e2e.test.ts)**

- [ ] [E016](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/annotations/ocrSelectionGeometry.e2e.test.ts#L251) drag-selects OCR words with real mouse input and aligns the DOM selection rect with rendered glyph ink

**[annotations/ocrSkewedColumnsDocx](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/annotations/ocrSkewedColumnsDocx.e2e.test.ts)**

- [ ] [E017](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/annotations/ocrSkewedColumnsDocx.e2e.test.ts#L141) sets the two columns side by side in DOCX, every recognized line whole and in column order

**[annotations/project8RecoveryCloseAcceptance](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/annotations/project8RecoveryCloseAcceptance.e2e.test.ts)**

- [ ] [E018](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/annotations/project8RecoveryCloseAcceptance.e2e.test.ts#L343) keeps Undo and Save whole around the Close question: %s
- [ ] [E019](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/annotations/project8RecoveryCloseAcceptance.e2e.test.ts#L382) Save commits recovered bytes and permits close without Save As
- [ ] [E020](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/annotations/project8RecoveryCloseAcceptance.e2e.test.ts#L393) rejects Save after the source changes while EVB is stopped
- [ ] [E021](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/annotations/project8RecoveryCloseAcceptance.e2e.test.ts#L420) Discard closes without committing recovered bytes
- [ ] [E022](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/annotations/project8RecoveryCloseAcceptance.e2e.test.ts#L431) failed Save leaves the recovered document dirty and checkpointable
- [ ] [E023](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/annotations/project8RecoveryCloseAcceptance.e2e.test.ts#L504) retains a failed dirty tab while a sibling tab restores across a crash

**[annotations/squigglyMarkup](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/annotations/squigglyMarkup.e2e.test.ts)**

- [ ] [E024](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/annotations/squigglyMarkup.e2e.test.ts#L372) authors, saves, and reopens a %s annotation
- [ ] [E025](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/annotations/squigglyMarkup.e2e.test.ts#L520) tolerates a foreign no-text highlight

**[annotations/textSelectOverHighlight](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/annotations/textSelectOverHighlight.e2e.test.ts)**

- [ ] [E026](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/annotations/textSelectOverHighlight.e2e.test.ts#L137) keeps a Locked highlight unchanged after arrow keys and Save
- [ ] [E027](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/annotations/textSelectOverHighlight.e2e.test.ts#L194) copies Hello after a CDP word drag through stacked highlights

**[annotations/unsavedWorkAnnotationRecovery](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/annotations/unsavedWorkAnnotationRecovery.e2e.test.ts)**

- [ ] [E028](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/annotations/unsavedWorkAnnotationRecovery.e2e.test.ts#L112) A46 restores an acknowledged note after a second crash while startup is password-gated
- [ ] [E029](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/annotations/unsavedWorkAnnotationRecovery.e2e.test.ts#L236) keeps accepted text when Escape arrives during recovery protection
- [ ] [E030](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/annotations/unsavedWorkAnnotationRecovery.e2e.test.ts#L281) keeps an edit made just before SIGTERM
- [ ] [E031](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/annotations/unsavedWorkAnnotationRecovery.e2e.test.ts#L332) hands the newest text to one linked editor with $action during $fault draft storage
- [ ] [E032](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/annotations/unsavedWorkAnnotationRecovery.e2e.test.ts#L436) recovers the PDF and the edit when the app dies in Save at the %s original
- [ ] [E033](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/annotations/unsavedWorkAnnotationRecovery.e2e.test.ts#L539) writes the edits when their recovery protection fails
- [ ] [E034](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/annotations/unsavedWorkAnnotationRecovery.e2e.test.ts#L635) restores committed FreeText through restart and Save As
- [ ] [E035](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/annotations/unsavedWorkAnnotationRecovery.e2e.test.ts#L728) protects and saves a new label on a document whose annotations alone exceed the draft budget
- [ ] [E036](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/annotations/unsavedWorkAnnotationRecovery.e2e.test.ts#L805) recovers and saves an admitted large image alongside another dirty document
- [ ] [E037](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/annotations/unsavedWorkAnnotationRecovery.e2e.test.ts#L954) restores an unsaved bookmark title and every open tab after a crash
- [ ] [E038](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/annotations/unsavedWorkAnnotationRecovery.e2e.test.ts#L1048) recovers a split PDF as one document when its first view is hidden


#### Documents · M06, M11, M14, M18, M22

**[documents/bookmarkRenameDestinations](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/documents/bookmarkRenameDestinations.e2e.test.ts)**

- [ ] [E039](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/documents/bookmarkRenameDestinations.e2e.test.ts#L30) reads labels and named outline targets from a %s catalog
- [ ] [E040](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/documents/bookmarkRenameDestinations.e2e.test.ts#L107) saves a rotated-page bookmark in displayed crop coordinates and reopens at its top
- [ ] [E041](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/documents/bookmarkRenameDestinations.e2e.test.ts#L146) saves an explicit named replacement at its new page after an accepted page target
- [ ] [E042](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/documents/bookmarkRenameDestinations.e2e.test.ts#L197) removes a deleted named target before the bookmark sidebar is opened
- [ ] [E043](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/documents/bookmarkRenameDestinations.e2e.test.ts#L230) keeps untouched remote, launch, URI and named targets when another bookmark is renamed
- [ ] [E044](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/documents/bookmarkRenameDestinations.e2e.test.ts#L325) keeps imported destinations when one bookmark title is renamed and saved

**[documents/djvuBookmarkDestinations](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/documents/djvuBookmarkDestinations.e2e.test.ts)**

- [ ] [E045](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/documents/djvuBookmarkDestinations.e2e.test.ts#L26) reports bookmark metadata failure and preserves the existing destination
- [ ] [E046](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/documents/djvuBookmarkDestinations.e2e.test.ts#L96) preserves component-ID bookmark targets in the saved PDF and navigates after reopening

**[documents/djvuConversionLifecycle](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/documents/djvuConversionLifecycle.e2e.test.ts)**

- [ ] [E047](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/documents/djvuConversionLifecycle.e2e.test.ts#L108) saves the conversion of a tab made cold by New Tab and shows it when the tab returns
- [ ] [E048](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/documents/djvuConversionLifecycle.e2e.test.ts#L176) publishes a two-page DjVu as multi-page TIFF across devices

**[documents/djvuConvertScratch](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/documents/djvuConvertScratch.e2e.test.ts)**

- [ ] [E049](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/documents/djvuConvertScratch.e2e.test.ts#L87) opens, converts and saves a DjVu whose path is longer than 260 characters

**[documents/djvuOpeningPageRead](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/documents/djvuOpeningPageRead.e2e.test.ts)**

- [ ] [E050](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/documents/djvuOpeningPageRead.e2e.test.ts#L22) opens a DjVu without asking the PDF opening-page reader for it

**[documents/djvuVisiblePageIndicator](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/documents/djvuVisiblePageIndicator.e2e.test.ts)**

- [ ] [E051](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/documents/djvuVisiblePageIndicator.e2e.test.ts#L15) renders the requested two-page DjVu with trailing no-break space beside its one-page sibling

**[documents/fileOpenLoaderContinuity](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/documents/fileOpenLoaderContinuity.e2e.test.ts)**

- [ ] [E052](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/documents/fileOpenLoaderContinuity.e2e.test.ts#L40) keeps a visible loading affordance from open trigger through first page paint without blank flashes
- [ ] [E053](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/documents/fileOpenLoaderContinuity.e2e.test.ts#L128) clears the opening loader and presents a visible error surface when opening a corrupt PDF fails

**[documents/inactivePdfTabs](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/documents/inactivePdfTabs.e2e.test.ts)**

- [ ] [E054](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/documents/inactivePdfTabs.e2e.test.ts#L85) reopens a PDF tab after changing the app language in Settings
- [ ] [E055](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/documents/inactivePdfTabs.e2e.test.ts#L178) keeps the PDF reading point at Fit Width under aggressive tab policy
- [ ] [E056](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/documents/inactivePdfTabs.e2e.test.ts#L222) keeps dry runs and metadata previews from selecting another tab

**[documents/jp2Open](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/documents/jp2Open.e2e.test.ts)**

- [ ] [E057](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/documents/jp2Open.e2e.test.ts#L39) opens a 1-bit CCITT Group 4 TIFF as a page with the source polarity

**[documents/pdfConformanceQuiet](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/documents/pdfConformanceQuiet.e2e.test.ts)**

- [ ] [E058](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/documents/pdfConformanceQuiet.e2e.test.ts#L65) reads conformance without an error report when a PDF has bytes after its EOF marker

**[documents/prBlockingSmoke](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/documents/prBlockingSmoke.e2e.test.ts)**

- [ ] [E059](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/documents/prBlockingSmoke.e2e.test.ts#L265) opens a PDF, persists a real IPC rotation, and navigates the viewer
- [ ] [E060](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/documents/prBlockingSmoke.e2e.test.ts#L401) keeps Recent actionable across document-tab close and reopen

**[documents/recentFiles](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/documents/recentFiles.e2e.test.ts)**

- [ ] [E061](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/documents/recentFiles.e2e.test.ts#L413) opens the exact recent source when two files share a basename
- [ ] [E062](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/documents/recentFiles.e2e.test.ts#L471) reopens a closed PDF at defaults unless remembering is enabled, and keeps an open checkpoint
- [ ] [E063](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/documents/recentFiles.e2e.test.ts#L619) closes an outlined PDF with an open note window to Start and reopens it from Recent with only its own outline
- [ ] [E064](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/documents/recentFiles.e2e.test.ts#L700) distinguishes an unavailable PDF from its adjacent same-name DjVu after restart
- [ ] [E065](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/documents/recentFiles.e2e.test.ts#L745) opens a persisted recent DjVu after restarting Electron

**[documents/recentHistoryResume](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/documents/recentHistoryResume.e2e.test.ts)**

- [ ] [E066](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/documents/recentHistoryResume.e2e.test.ts#L198) preserves the reading page after Save changes and close
- [ ] [E067](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/documents/recentHistoryResume.e2e.test.ts#L257) keeps an Aggressive cold tab resumable after Clear History


#### Drawing · M13–M17

**[drawing/annotationControls](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/drawing/annotationControls.e2e.test.ts)**

- [ ] [E068](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/drawing/annotationControls.e2e.test.ts#L104) preserves the original normal appearance until a supported semantic edit
- [ ] [E069](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/drawing/annotationControls.e2e.test.ts#L793) places one text box through sequential keyboard activation and reopens it
- [ ] [E070](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/drawing/annotationControls.e2e.test.ts#L881) commits completed IME text without a following ordinary input through Save and reopen

**[drawing/annotationLifecycle](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/drawing/annotationLifecycle.e2e.test.ts)**

- [ ] [E071](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/drawing/annotationLifecycle.e2e.test.ts#L1346) saves imported %s comment Undo and Redo without moving its geometry
- [ ] [E072](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/drawing/annotationLifecycle.e2e.test.ts#L1422) #1686 saves a recovered note draft typed during rotation readback in the rotated page frame
- [ ] [E073](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/drawing/annotationLifecycle.e2e.test.ts#L1434) #1686 keeps a note without /NM deleted during a page reorder readback deleted
- [ ] [E074](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/drawing/annotationLifecycle.e2e.test.ts#L1480) preserves imported annotation geometry when Save is pressed during rotation readback
- [ ] [E075](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/drawing/annotationLifecycle.e2e.test.ts#L1523) #1677 saves the restored %s at its original position after Undo of a saved deletion
- [ ] [E076](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/drawing/annotationLifecycle.e2e.test.ts#L1588) #1677 saves a newly clicked note where it shows
- [ ] [E077](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/drawing/annotationLifecycle.e2e.test.ts#L1604) creates every shape, draw preset and markup with matching styles, undo, save and hard reopen
- [ ] [E078](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/drawing/annotationLifecycle.e2e.test.ts#L1778) supports keyboard editing for every canonical kind and atomic mixed selection history
- [ ] [E079](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/drawing/annotationLifecycle.e2e.test.ts#L2099) places a stamp through the editor layer and round-trips its edited geometry
- [ ] [E080](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/drawing/annotationLifecycle.e2e.test.ts#L2305) creates and edits a text box through the active workspace pointer path
- [ ] [E081](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/drawing/annotationLifecycle.e2e.test.ts#L2422) round-trips a canonical sticky note after editing, recoloring, and moving it
- [ ] [E082](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/drawing/annotationLifecycle.e2e.test.ts#L2550) persists a restored note after undo before saving a second note
- [ ] [E083](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/drawing/annotationLifecycle.e2e.test.ts#L2610) keeps saved highlight create undo and redo coherent across intervening saves
- [ ] [E084](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/drawing/annotationLifecycle.e2e.test.ts#L2650) restores a persisted highlight after saving its sidebar deletion and undoing

**[drawing/annotationTextInteraction](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/drawing/annotationTextInteraction.e2e.test.ts)**

- [ ] [E085](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/drawing/annotationTextInteraction.e2e.test.ts#L416) merges overlapping highlights through undo, save, and reopen
- [ ] [E086](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/drawing/annotationTextInteraction.e2e.test.ts#L527) keeps a drag that starts beside a line on that line after an earlier selection
- [ ] [E087](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/drawing/annotationTextInteraction.e2e.test.ts#L621) annotates text inside a search result without dropping the decorated text nodes
- [ ] [E088](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/drawing/annotationTextInteraction.e2e.test.ts#L673) commits a mouse drag when capture is lost immediately before pointerup
- [ ] [E089](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/drawing/annotationTextInteraction.e2e.test.ts#L725) saves after every new text box was discarded and can still undo the deletion

**[drawing/drawShapeLifecycle](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/drawing/drawShapeLifecycle.e2e.test.ts)**

- [ ] [E090](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/drawing/drawShapeLifecycle.e2e.test.ts#L1387) preserves foreign threads, closed arrows and skewed markup through a sibling edit and comment Save
- [ ] [E091](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/drawing/drawShapeLifecycle.e2e.test.ts#L1494) keeps drawing undo and redo coherent after saving the new shape

**[drawing/sharedPdfSplit](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/drawing/sharedPdfSplit.e2e.test.ts)**

- [ ] [E092](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/drawing/sharedPdfSplit.e2e.test.ts#L809) keeps the newer note draft dirty $scenario
- [ ] [E093](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/drawing/sharedPdfSplit.e2e.test.ts#L856) keeps the note draft and refuses to quit when Save publication fails
- [ ] [E094](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/drawing/sharedPdfSplit.e2e.test.ts#L903) shows one document in two views with shared edits, undo, dirty state and save, and separate placement
- [ ] [E095](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/drawing/sharedPdfSplit.e2e.test.ts#L1178) saves page labels numbered in one view from the other view
- [ ] [E096](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/drawing/sharedPdfSplit.e2e.test.ts#L1226) keeps a bookmark renamed and saved in one view when the other view opens its bookmarks and saves
- [ ] [E097](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/drawing/sharedPdfSplit.e2e.test.ts#L1282) keeps the other view on the page it reads when one view deletes an earlier page
- [ ] [E098](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/drawing/sharedPdfSplit.e2e.test.ts#L1437) keeps the unsaved edits in the other view when one view opens the same file again
- [ ] [E099](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/drawing/sharedPdfSplit.e2e.test.ts#L1499) #2411 scopes annotation and marked-content IDs in split panes, preserves Electron AX reading order, and activates links via keyboard


#### Nightly · M07, M17, M22, M25

**[nightly/exact-pdf/largePdfAnnotationSave](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/nightly/exact-pdf/largePdfAnnotationSave.e2e.test.ts)**

- [ ] [E100](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/nightly/exact-pdf/largePdfAnnotationSave.e2e.test.ts#L908) imports a Text annotation with its Popup and preserves it through a clean save and hard restart
- [ ] [E101](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/nightly/exact-pdf/largePdfAnnotationSave.e2e.test.ts#L1003) keeps ordinary FreeText visible through issue 139 save and layout transitions

**[nightly/exact-pdf/largePdfNativeAnnotationMatrix](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/nightly/exact-pdf/largePdfNativeAnnotationMatrix.e2e.test.ts)**

- [ ] [E102](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/nightly/exact-pdf/largePdfNativeAnnotationMatrix.e2e.test.ts#L797) creates, updates, deletes, recreates, saves, and hard-reopens canonical annotations

**[nightly/exact-pdf/macOsPrintAcceptance](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/nightly/exact-pdf/macOsPrintAcceptance.e2e.test.ts)**

- [ ] [E103](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/nightly/exact-pdf/macOsPrintAcceptance.e2e.test.ts#L297) prints page 1 of the exact 882-page PDF through the real system sheet

**[nightly/exact-pdf/xlargeDocumentAcceptance](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/nightly/exact-pdf/xlargeDocumentAcceptance.e2e.test.ts)**

- [ ] [E104](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/nightly/exact-pdf/xlargeDocumentAcceptance.e2e.test.ts#L1342) keeps embedded annotations across two sessions and a fresh renderer save/reopen

**[nightly/large-pdf/largePdfAdditiveAnnotationSave](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/nightly/large-pdf/largePdfAdditiveAnnotationSave.e2e.test.ts)**

- [ ] [E105](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/nightly/large-pdf/largePdfAdditiveAnnotationSave.e2e.test.ts#L183) saves a new highlight, rectangle and text box separately and reopens them

**[nightly/large-pdf/largePdfAnnotationSave](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/nightly/large-pdf/largePdfAnnotationSave.e2e.test.ts)**

- [ ] [E106](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/nightly/large-pdf/largePdfAnnotationSave.e2e.test.ts#L130) saves canonical notes and text boxes with multiple edits on a large PDF

**[nightly/large-pdf/largePdfOpening](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/nightly/large-pdf/largePdfOpening.e2e.test.ts)**

- [ ] [E107](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/nightly/large-pdf/largePdfOpening.e2e.test.ts#L153) keeps a 21601-page PDF responsive and its toolbar accurate after scrollbar drags and wheel scrolling

**[nightly/large-pdf/nativePdfSplitPaneLifecycle](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/nightly/large-pdf/nativePdfSplitPaneLifecycle.e2e.test.ts)**

- [ ] [E108](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/nightly/large-pdf/nativePdfSplitPaneLifecycle.e2e.test.ts#L166) shows a Split Right view of an oversized PDF as the same document

**[nightly/search/searchIndexConcurrency](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/nightly/search/searchIndexConcurrency.e2e.test.ts)**

- [ ] [E109](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/nightly/search/searchIndexConcurrency.e2e.test.ts#L25) shows an early page match while a long document is still being indexed

**[nightly/visible-window/macOsPrintAcceptance](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/nightly/visible-window/macOsPrintAcceptance.e2e.test.ts)**

- [ ] [E110](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/nightly/visible-window/macOsPrintAcceptance.e2e.test.ts#L144) composes first-page-single output as uniform landscape spreads before native handoff


#### Save · M12–M14, M17–M18

**[save/compactPageLabelsStructuralOperations](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/save/compactPageLabelsStructuralOperations.e2e.test.ts)**

- [ ] [E111](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/save/compactPageLabelsStructuralOperations.e2e.test.ts#L298) tells a refused page edit once and retains the document and pending edits
- [ ] [E112](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/save/compactPageLabelsStructuralOperations.e2e.test.ts#L462) keeps every compact label through mutations, save, and reopen

**[save/heavyInkSave](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/save/heavyInkSave.e2e.test.ts)**

- [ ] [E113](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/save/heavyInkSave.e2e.test.ts#L152) saves and reopens heavy freehand ink drawings past the 100,000-point mutation ceiling

**[save/moveDirtyTabSave](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/save/moveDirtyTabSave.e2e.test.ts)**

- [ ] [E114](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/save/moveDirtyTabSave.e2e.test.ts#L137) transfers the committed annotation and saves a later edit with it

**[save/moveTabViewState](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/save/moveTabViewState.e2e.test.ts)**

- [ ] [E115](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/save/moveTabViewState.e2e.test.ts#L112) keeps accepted work when a person attempts %s during a move

**[save/nativeSaveReopen](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/save/nativeSaveReopen.e2e.test.ts)**

- [ ] [E116](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/save/nativeSaveReopen.e2e.test.ts#L450) saves annotation changes as a separate file and continues editing after fresh reopen
- [ ] [E117](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/save/nativeSaveReopen.e2e.test.ts#L507) creates, edits, resizes, moves, recolors, undoes, saves, and reopens a text box
- [ ] [E118](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/save/nativeSaveReopen.e2e.test.ts#L923) repairs a metadata-rich PDF with a dirty annotation and reopens the repaired result

**[save/optimizePdfDialog](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/save/optimizePdfDialog.e2e.test.ts)**

- [ ] [E119](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/save/optimizePdfDialog.e2e.test.ts#L208) keeps a Figure and its default OFF layer connected after Optimize saves a smaller JPEG copy
- [ ] [E120](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/save/optimizePdfDialog.e2e.test.ts#L291) hides a running Optimize to the pane activity row and reveals the same run and its copy
- [ ] [E121](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/save/optimizePdfDialog.e2e.test.ts#L374) saves a lossless copy of the searchable CCITT scan, then explains why its compact copy cannot shrink further

**[save/rendererCrashRecovery](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/save/rendererCrashRecovery.e2e.test.ts)**

- [ ] [E122](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/save/rendererCrashRecovery.e2e.test.ts#L49) does not reopen a document whose restore ended the renderer, says so, and keeps the workspace usable
- [ ] [E123](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/save/rendererCrashRecovery.e2e.test.ts#L158) #1609 reports a corrupt orphan manifest through the existing recovery notice

**[save/savePipeline](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/save/savePipeline.e2e.test.ts)**

- [ ] [E124](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/save/savePipeline.e2e.test.ts#L342) keeps a note accepted during Save in the saved file or dirty for the next save
- [ ] [E125](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/save/savePipeline.e2e.test.ts#L404) names a native save permission refusal and preserves the note for Save As
- [ ] [E126](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/save/savePipeline.e2e.test.ts#L472) renders unseen pages and saves edits after the open PDF moves out of its folder
- [ ] [E127](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/save/savePipeline.e2e.test.ts#L510) refuses to overwrite a PDF another program replaced after changing one byte
- [ ] [E128](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/save/savePipeline.e2e.test.ts#L594) damaged xref admission: saves a typed sticky note into a PDF with %s
- [ ] [E129](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/save/savePipeline.e2e.test.ts#L636) leaves no process, handle, or partial write behind when the app is stopped hard mid-save
- [ ] [E130](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/save/savePipeline.e2e.test.ts#L709) invalidates a same-size drifted staged artifact before commit

**[save/savePipelineBenchmark](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/save/savePipelineBenchmark.e2e.test.ts)**

- [ ] [E131](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/save/savePipelineBenchmark.e2e.test.ts#L134) records repeated real-app saves in an isolated headless session

**[save/savedAnnotationPageOperation](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/save/savedAnnotationPageOperation.e2e.test.ts)**

- [ ] [E132](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/save/savedAnnotationPageOperation.e2e.test.ts#L31) preserves tagged pages through real page deletion input
- [ ] [E133](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/save/savedAnnotationPageOperation.e2e.test.ts#L172) materializes edits, deletion and a moved saved note before deleting an earlier page
- [ ] [E134](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/save/savedAnnotationPageOperation.e2e.test.ts#L345) recovers object damage for Delete with one Undo, Redo and a saved surviving page

**[save/unsavedWorkDraftRecovery](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/save/unsavedWorkDraftRecovery.e2e.test.ts)**

- [ ] [E135](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/save/unsavedWorkDraftRecovery.e2e.test.ts#L32) restores focused text-box typing after SIGKILL following a durable draft write
- [ ] [E136](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/save/unsavedWorkDraftRecovery.e2e.test.ts#L181) keeps a restored tab's unsaved changes for a later start when its working copy is missing
- [ ] [E137](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/save/unsavedWorkDraftRecovery.e2e.test.ts#L276) saves unsaved notes whose pending Save plan is past 4 MiB

**[save/unsavedWorkQuit](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/save/unsavedWorkQuit.e2e.test.ts)**

- [ ] [E138](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/save/unsavedWorkQuit.e2e.test.ts#L82) asks before quitting a saved PDF and Cancel keeps the unsaved edit and source intact
- [ ] [E139](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/save/unsavedWorkQuit.e2e.test.ts#L197) saves and quits when Save changes is chosen after the Quit prompt has been open for a while
- [ ] [E140](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/save/unsavedWorkQuit.e2e.test.ts#L251) closes only the active tab and keeps the window


#### Scan Cleanup · M21, M23

**[scan-cleanup/assistantDraftRevision](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/scan-cleanup/assistantDraftRevision.e2e.test.ts)**

- [ ] [E141](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/scan-cleanup/assistantDraftRevision.e2e.test.ts#L30) lets an assistant turn read its document after the turn saves it
- [ ] [E142](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/scan-cleanup/assistantDraftRevision.e2e.test.ts#L68) keeps assistant panels independent per tab and completes background resource reads after switching tabs

**[scan-cleanup/scanCleanupBornDigitalSpreads](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/scan-cleanup/scanCleanupBornDigitalSpreads.e2e.test.ts)**

- [ ] [E143](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/scan-cleanup/scanCleanupBornDigitalSpreads.e2e.test.ts#L192) cuts every facing pair where its pages meet and keeps each page's text
- [ ] [E144](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/scan-cleanup/scanCleanupBornDigitalSpreads.e2e.test.ts#L201) names the source pages whose text a split could not keep

**[scan-cleanup/scanCleanupCatalogNavigation](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/scan-cleanup/scanCleanupCatalogNavigation.e2e.test.ts)**

- [ ] [E145](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/scan-cleanup/scanCleanupCatalogNavigation.e2e.test.ts#L21) keeps nested bookmarks, named destinations and labels on raster replacements

**[scan-cleanup/scanCleanupFinalAnnotationGraph](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/scan-cleanup/scanCleanupFinalAnnotationGraph.e2e.test.ts)**

- [ ] [E146](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/scan-cleanup/scanCleanupFinalAnnotationGraph.e2e.test.ts#L15) preserves searchable hidden OCR with text state outside BT/ET

**[scan-cleanup/scanCleanupInkPlacement](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/scan-cleanup/scanCleanupInkPlacement.e2e.test.ts)**

- [ ] [E147](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/scan-cleanup/scanCleanupInkPlacement.e2e.test.ts#L174) places the facing index in the preview and saved raster while removing the rail and preserving the plate border
- [ ] [E148](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/scan-cleanup/scanCleanupInkPlacement.e2e.test.ts#L223) keeps the Original images plate and clips source text outside its placed crop

**[scan-cleanup/scanCleanupLowDpiLargePage](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/scan-cleanup/scanCleanupLowDpiLargePage.e2e.test.ts)**

- [ ] [E149](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/scan-cleanup/scanCleanupLowDpiLargePage.e2e.test.ts#L50) previews the cleaned page instead of reporting it unavailable

**[scan-cleanup/scanCleanupTabRestore](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/scan-cleanup/scanCleanupTabRestore.e2e.test.ts)**

- [ ] [E150](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/scan-cleanup/scanCleanupTabRestore.e2e.test.ts#L15) keeps page 2 rotation and its customized dot after Done and reopen

**[scan-cleanup/scanCleanupTonalPreservation](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/scan-cleanup/scanCleanupTonalPreservation.e2e.test.ts)**

- [ ] [E151](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/scan-cleanup/scanCleanupTonalPreservation.e2e.test.ts#L176) preserves continuous midtones on a tonal plate through the Electron Auto export path

**[scan-cleanup/scanCleanupToolbarContract](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/scan-cleanup/scanCleanupToolbarContract.e2e.test.ts)**

- [ ] [E152](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/scan-cleanup/scanCleanupToolbarContract.e2e.test.ts#L75) refuses a reopened file at the completed output path
- [ ] [E153](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/scan-cleanup/scanCleanupToolbarContract.e2e.test.ts#L126) saves the cleaned output, not the tab that is active when the toast is clicked


#### Smoke · M11, M20–M22, M26

**[smoke/appUpdaterUx](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/smoke/appUpdaterUx.e2e.test.ts)**

- [ ] [E154](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/smoke/appUpdaterUx.e2e.test.ts#L204) selects Nightly through Settings and keeps it across a settings save and renderer restart
- [ ] [E155](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/smoke/appUpdaterUx.e2e.test.ts#L275) shows check loader, live download progress, and restart prompt against a local update feed
- [ ] [E156](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/smoke/appUpdaterUx.e2e.test.ts#L440) triggers a manual check from the status bar button, shows an up-to-date toast without a modal, and restores the idle version without shifting the slot
- [ ] [E157](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/smoke/appUpdaterUx.e2e.test.ts#L561) surfaces a visible error toast and retry control when update download fails

**[smoke/blockingPdfSaveSmoke](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/smoke/blockingPdfSaveSmoke.e2e.test.ts)**

- [ ] [E158](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/smoke/blockingPdfSaveSmoke.e2e.test.ts#L186) saves a combined PDF whose open failed, and Retry opens the kept file
- [ ] [E159](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/smoke/blockingPdfSaveSmoke.e2e.test.ts#L248) saves one bounded pressure annotation and reopens it in a fresh Electron process

**[smoke/djvuPrintHandoff](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/smoke/djvuPrintHandoff.e2e.test.ts)**

- [ ] [E160](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/smoke/djvuPrintHandoff.e2e.test.ts#L74) prints selected DjVu pages to a multi-page nonblank PDF surface

**[smoke/emptyWorkspaceToolbar](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/smoke/emptyWorkspaceToolbar.e2e.test.ts)**

- [ ] [E161](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/smoke/emptyWorkspaceToolbar.e2e.test.ts#L11) #1608 shows feedback when Copy path is denied by the clipboard

**[smoke/ocrLanguageModels](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/smoke/ocrLanguageModels.e2e.test.ts)**

- [ ] [E162](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/smoke/ocrLanguageModels.e2e.test.ts#L161) writes printed Latin æ and œ into the saved PDF without a long-s page
- [ ] [E163](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/smoke/ocrLanguageModels.e2e.test.ts#L175) reads modern Greek with the sub-language its model loads

**[smoke/scanCleanupRequiredPageOps](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/smoke/scanCleanupRequiredPageOps.e2e.test.ts)**

- [ ] [E164](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/smoke/scanCleanupRequiredPageOps.e2e.test.ts#L44) completes a %s run with preserve quality and match size unchecked
- [ ] [E165](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/smoke/scanCleanupRequiredPageOps.e2e.test.ts#L202) brings back a finished output that was never opened, behind the tab the reader is in, once the window reloads

**[smoke/startupHydration](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/smoke/startupHydration.e2e.test.ts)**

- [ ] [E166](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/smoke/startupHydration.e2e.test.ts#L19) opens one encrypted startup document after holding the password prompt open
- [ ] [E167](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/smoke/startupHydration.e2e.test.ts#L124) opens and renders a literal quoted PDF filename on a cold CLI launch

**[smoke/userInput](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/smoke/userInput.e2e.test.ts)**

- [ ] [E168](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/smoke/userInput.e2e.test.ts#L116) keeps typing after a menu Select All in the focused page-label field


#### Viewer · M05, M15–M16, M22

**[viewer/pageNumberEditorCaret](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/viewer/pageNumberEditorCaret.e2e.test.ts)**

- [ ] [E169](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/viewer/pageNumberEditorCaret.e2e.test.ts#L11) goes to the lowercase label a typed value names, not the uppercase label of the same letters
- [ ] [E170](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/viewer/pageNumberEditorCaret.e2e.test.ts#L33) displays Roman, offset, and prefixed page labels without clipping or width jitter

**[viewer/pageNumberingStartLimit](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/viewer/pageNumberingStartLimit.e2e.test.ts)**

- [ ] [E171](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/viewer/pageNumberingStartLimit.e2e.test.ts#L29) deletes pages with recoverable page-label trees and preserves the labels PDF.js displays
- [ ] [E172](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/viewer/pageNumberingStartLimit.e2e.test.ts#L96) keeps the label of a page the edit did not touch when one page is renumbered and saved

**[viewer/printNativeFallback](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/viewer/printNativeFallback.e2e.test.ts)**

- [ ] [E173](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/viewer/printNativeFallback.e2e.test.ts#L31) prints single Auto when the native layout tool is unavailable

**[viewer/rapidPdfNavigation](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/viewer/rapidPdfNavigation.e2e.test.ts)**

- [ ] [E174](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/viewer/rapidPdfNavigation.e2e.test.ts#L371) renders page 7 after toolbar next navigation to page 10 and previous navigation back

**[viewer/standardPdfFitModeContinuity](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/viewer/standardPdfFitModeContinuity.e2e.test.ts)**

- [ ] [E175](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/viewer/standardPdfFitModeContinuity.e2e.test.ts#L849) keeps page, viewport authority, and toolbar converged across repeated fit changes
- [ ] [E176](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/viewer/standardPdfFitModeContinuity.e2e.test.ts#L1050) hands the sidebar to the opening document and keeps an invalid open recoverable
- [ ] [E177](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/viewer/standardPdfFitModeContinuity.e2e.test.ts#L1203) keeps the right edge of a zoomed page at the native wheel limit

**[viewer/viewerInvariantJourney](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/viewer/viewerInvariantJourney.e2e.test.ts)**

- [ ] [E178](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/viewer/viewerInvariantJourney.e2e.test.ts#L77) holds the user-level viewer invariants through a composed reading session

**[viewer/viewerSmoke](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/viewer/viewerSmoke.e2e.test.ts)**

- [ ] [E179](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/viewer/viewerSmoke.e2e.test.ts#L326) closes and reopens an annotated PDF without crashing its workspace host
- [ ] [E180](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/viewer/viewerSmoke.e2e.test.ts#L404) loads Scan Cleanup through its skeleton, detection, and narrow overflow entry
- [ ] [E181](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/viewer/viewerSmoke.e2e.test.ts#L763) keeps the PDF viewport scrollable, navigable, and scalable
- [ ] [E182](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/viewer/viewerSmoke.e2e.test.ts#L824) reaches later search matches through bounded next and previous windows
- [ ] [E183](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/viewer/viewerSmoke.e2e.test.ts#L997) finds text set in a non-embedded CJK font on a later page
- [ ] [E184](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/viewer/viewerSmoke.e2e.test.ts#L1071) hands off the first dirty path-backed print without saving the original
- [ ] [E185](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/viewer/viewerSmoke.e2e.test.ts#L1132) prints a typed page range of a PDF through the print dialog
- [ ] [E186](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/viewer/viewerSmoke.e2e.test.ts#L1208) exports a page with a repaired cross-reference table as a decodable image
- [ ] [E187](https://github.com/evb0110/evb-viewer/blob/0d75f5d0235cbd3424521bf6a9c93b075cba3464/tests/e2e/electron/viewer/viewerSmoke.e2e.test.ts#L1313) contains and cancels the native DjVu conversion progress modal with Escape

### D4. Coverage still to establish

The inventory above does not certify every path. Treat the following as verification assignments until someone cites a covering test and reproduces the outcome. They are not findings that no tests exist.

1. **Menu to OS result.** Invoke Repair and Save, Print Current Page, multipage TIFF, insert from clipboard and file, page insert/extract and merge windows from their actual entry points. Verify the resulting files, destination or visible state.
2. **Precision under pressure.** Repeat a rapid direction change while the first sharp frame is pending, with a second window, reduced memory and a hidden marker unique to each page. Inspect which page the user saw first and last.
3. **Text and recovery.** Open a protected, signed or external document as policy permits. Start a composed note, hold a pending reply, move the tab, change scale, kill the process after checkpoint, reopen, save a permitted copy and compare surviving fields.
4. **Assistant scope.** Provider setup, all supported model options, settings migration, steering, attachments, preset flows and stale-effect rejection need installed-client or controlled-protocol evidence. No live paid provider is required for initial deterministic tests.
5. **Return channel.** Upgrade exactly as a user would. Edit a document using the native build and leave a second edit recoverable. Apply the compatible next package, then verify the destination, recovered copy, associations, preferences and disable states. Repeat with the fallback build.
6. **Cross-client preservation.** For every shared change run browser, extension and Android compatibility checks on affected contracts, including OPFS and browser publication rules, extension static assets and CSP, Android foreground output acknowledgement and supported file grants. Replacing desktop must not make those clients accidental test casualties.

## Provenance

Background only. Nothing here is a task.

- **Drafts 1 to 4** were written as a proposal for a scrutinizing review. Two adversarial reviews and a 15-report review of draft 1 were checked against the pinned source and folded in. Draft 4 made Windows, macOS and Linux equal targets from the first prototype.
- **Draft 5** turned the proposal into this execution ledger. It added section 0, settled the open decisions (D08–D23), stated the owner-vetoable assumptions (AS1–AS8), rewrote section 14 as stage briefs, added sections 16–18 and bounded the verification catalogue (W12). The reference content of sections 1–13, 15 and the appendices is otherwise that of draft 4.
- **Draft 6** folded in the owner's decisions of 19 December 2026 (D24, the M28 row, section 18) and the working-base notes on on-demand OCR models, and fixed two stale facts found by a bounded consistency audit.
- **R01–R15** in this file refer to the 15 reports of the earlier rewrite review, `EVB-Viewer-GPUI-Rewrite-Raw-Review.md`, SHA-256 `774cabbcf28f2efe3f6447b9e14b733eda1a1296666f9577e5b424a992e7b20d`. The later ledger review is `EVB-Viewer-Desktop-Rust-GPUI-Ledger-Raw-Review.md`, SHA-256 `aebeb32915e95b9176498cae5352734171acbe0209d859b8935cee53e779c964`. Neither file is needed to do the work. Third-party test results in them are background unless this ledger states a local check.
- **Checked on 19 December 2026 for draft 5:** the BASE to `main` difference, the GPUI 0.3.0 tag, crates.io family and toolchain pin, the state of upstream issues 262 and 438, the engine entry points, the classifier's unmatched-path rule, the fleet lanes of section 0.7 and the private-name denylist.
- **Checked on 19 December 2026 for draft 6** against `main` `0a89e75d07`: the signing gates and secrets of `release.yml`, the Nightly path through `release-nightly.mjs`, the on-demand OCR model change, the cited files changed since BASE, the engine modes, the classifier fallback and the package.json script names the ledger cites.

**End of ledger.**
