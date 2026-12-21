# Stable, Nightly and EVB Viewer Next

The Electron desktop app has one installation and one update preference. In Settings → Updates,
choosing Nightly opts into a less-tested feed and also receives newer Stable
releases whenever Stable overtakes Nightly. Selecting Nightly does not install
anything by itself. If the selected build is ahead of Stable, changing back to
Stable keeps the current build and its data until a newer Stable is available.
Never uninstall, clear data or bypass a platform downgrade check to change tracks.

- Standalone desktop builds check for an actual platform feed before saving Nightly.
  The browser and Store builds don't use this installer switch.
- Android keeps the same application ID, APK signing identity and OTA public
  trust. ABI 5 installations need the first channel-aware Stable **APK**, not
  a web update. Crossing tracks always requires an APK and Android confirmation.
  Existing same-track OTA verification and storage compatibility still apply.
- `/api/releases/latest` remains Stable, with its existing rollout and withdrawal
  policy. `?channel=nightly` selects only eligible prereleases. A missing Nightly
  still blocks opting into Nightly, while clients already subscribed to Nightly
  compare both endpoints and offer whichever eligible release is newer using
  that release's own verification track and mirror prefix.
- This is a manual installer release. It does not schedule Nightlies, modify the
  production hosted viewer (`web.evb-viewer.com`), or prune historical Nightlies.
  When publishing the optional temporary/nightly web environment (`deploy:web:temp`
  or `deploy:web:nightly`), builds target the isolated `evb-viewer-nightly` project
  with `EVB_NOINDEX=1` (`X-Robots-Tag: noindex, nofollow`, `Disallow: /`, no sitemap).

## First release gates

Keep `NIGHTLY_RELEASE_READY` off until the protected release and return path
have been proved. Dispatch only from protected main. Use the existing protected
`android-release` signer for both channels, the same trusted OTA key IDs and
certificate pin, and both `EVB_ANDROID_RELEASE_ENABLED=true` and
`EVB_ANDROID_NIGHTLY_RELEASE_ENABLED=true` for a live Nightly. Never upload
private signing material to a development machine or a public artifact.

Keep the `android-drill` environment restricted to main and empty of production
keys. A release drill creates a temporary identity; it is not a real update test.
Check [the offline migration path](../scripts/android/qa/README.md#channel-switch-migration-drill-api-36)
separately. Never distribute fixture APKs.

Use a main-only `nightly` environment. Scope the dedicated
`NIGHTLY_MIRROR_S3_*` identity to the existing bucket's `evb-viewer/nightly/`
tree, including `drill/<run-id>/`. Outside that prefix it may only **read**
`evb-viewer/channels/stable.json` to witness Stable isolation. Check effective
object and list permissions before dispatch. Do not give the Nightly publisher a
Stable write key. GitHub Latest and the Stable pointer must be unchanged after
a drill or a publish. Public mirror routes never expose transaction objects.

Require signed macOS installers and check continuity against a verified
Stable build: macOS Developer ID, bundle ID, `EVB_MACOS_DEVELOPER_TEAM_ID`,
notarization and signed update apply.

Windows Stable and Nightly remain unsigned until enrolled with a Windows
Authenticode certificate. To enroll, set the repository variable
`EVB_WINDOWS_UPDATER_PUBLISHER` to the exact signing certificate common name
(not the certificate or a fingerprint), and configure both protected
environments (`WIN_CSC_LINK` and `WIN_CSC_KEY_PASSWORD`) to sign with that
publisher. Once enrolled, cut a signed Stable first: Nightly's Windows jobs
then verify GitHub Latest's architecture-specific updater feed, artifact
hashes, and Authenticode publisher before packaging, and both tracks require
valid signatures embedding that same publisher. Keep the pin configured in
Stable while users may still be on Nightly, even if Nightly is paused. Never
weaken signature verification once enrolled.

## Manual cut for Electron and Android

Use a clean checkout of `evb0110/evb-viewer` and the exact green main push.
First run this read-only plan (it fetches Git refs; it does not dispatch):

```sh
pnpm run release:nightly -- --preflight --plan-json --if-changed
```

`skip: true` means the same SHA already has a completed Nightly and has not
been overtaken by Stable. For a new cut, the tag is
`v<next-patch>-nightly.YYYYMMDD.N`. The UTC date is not an Android counter.
Reserve N=1…9 across **all dates** for this next patch. Count attempted live
runs, refs, drafts, publications and withdrawals. A failed build can leave
signed packages. Keep all tags, never move them, and never recycle a slot.
Once nine are used, cut Stable before another Nightly.

For example: Stable 0.1.606 (106060), Nightly 0.1.607-nightly.20261215.1
(106061), the next Nightly on another day (106062), Stable 0.1.607 (106070).
Changing Stable's code scale would break the manifest reader already installed
on older Android devices.

Only after explicit authorization:

- `pnpm run release:nightly -- --dry-run` dispatches a **real isolated drill**.
  Verify the disposable Android identity, desktop signing, unchanged Stable
  pointer and GitHub Latest, and cleanup of this run's draft and drill objects.
- `pnpm run release:nightly -- --if-changed` dispatches a live installer release
  only after the gates above. Both channels share the Release workflow lock.
  Do not start competing releases. Recheck SHA, run ID, attempt, tag and
  producer artifact IDs. A changed main or Stable frontier requires a new plan.
  Once dispatched, a merge to main does not invalidate the run: publication,
  like Stable's, requires only that the candidate is still on main and
  includes the latest Stable and Nightly.
- Wait for the exact Release run. Check `pnpm run release:status -- <tag>`,
  Nightly selection, metadata, signed installers and the unchanged Stable
  catalog and pointer. Never report a successful install based on packaging.
- To promote the newest completed Nightly's source, inspect
  `pnpm run release:cut -- --from-nightly --preflight --plan-json` and then
  use the ordinary protected Stable cut with `--from-nightly` if authorized.
  Rebuild and verify a numeric Stable release; never relabel a Nightly artifact.

For a failure, inspect the exact run. Retry failed jobs of that same run only
when its candidate is still valid. If release bytes are already public, never
edit or re-sign them. Close the write gate to stop future publications; also
withdraw a bad release from selection and verify every active delivery path.
Repair with a strictly newer signed build. A write gate alone does not remove
a release that users can already download.

## Standalone EVB Viewer Next

Next installs alongside the Electron app. It has its own profile and accepts
only Next updates. Keep the existing Stable and Nightly commands, Android,
mirrors and Store separate. The shared release workflow permits one run at a time.

For the private installation and recovery rehearsal, dispatch `release.yml`
on protected `main` with `channel=nightly`, the exact green `candidate_sha`,
`dry_run=true` and `native_drill=true`. Leave the version and tag blank and
both `android` and `publish_next` off. The five jobs keep their installations,
loopback feeds and test credentials on the runners.

After M27 sign-off and publication clearance, use a clean checkout and run
`node scripts/release/cut-next.mjs --plan`. This checks the shared slot and
push CI, updates Git refs and prints the candidate SHA, version and tag.
It never dispatches. Next uses `next-v<next-patch>-nightly.YYYYMMDD.N`.
Its sequence starts at 1 each UTC day. Failed attempts, drafts, withdrawn
releases and tags reserve their slots independently of Electron.

Dispatch `release.yml` once on `main` with `channel=nightly`, `publish_next=true`,
`candidate_sha` and `version` from the plan, from an up-to-date `origin/main`
checkout. Leave `tag` blank and all other switches off. The Next cut uses a
**two-phase freeze**:

1. **Full freeze (Phase 1):** Keep `main` fixed through `Validate release target and credentials`
   and `Reserve EVB Viewer Next tag` so the candidate stays at `origin/main` while the
   tag is pinned. Once `Reserve EVB Viewer Next tag` succeeds, app/code merges may
   resume freely (`APP MERGES OK`).
2. **`.github/` freeze (Phase 2):** Keep `.github/` unchanged on `main` until
   `Verify and publish EVB Viewer Next` (`finalize_next`) publishes the GitHub Release
   (`FREEZE OVER`). GitHub enforces a workflow-token restriction on both `POST git/refs`
   and `POST /releases` when `.github/` diverges from the target commit: N1 (`50814806743`)
   published cleanly while `main` had a `ci.yml` edit (#2710), whereas N3 (`50859322086`,
   `POST git/refs` after #2787/#2791) and N4 (`50871560023`, `POST /releases` after
   `reserve_next_tag` succeeded and #2804/#2806 merged) both returned
   `403 Resource not accessible by integration`. Because GitHub's exact rule is narrower
   than "any workflow diff", freezing all of `.github/` until publish is the safe superset,
   reinforced on PRs by the `Publication Policy` check (`scripts/release/live-release-freeze.mjs`,
   also exposed as `cut-next.mjs --assert-no-live-release-in-flight`),
   which blocks `.github/` PRs while any live Stable, Electron Nightly, or Next `release.yml`
   run is in flight (ignoring drill runs). The PR guard only catches `.github/` PRs whose CI
   runs during the freeze; already-green auto-merge PRs must be paused by whoever cuts the
   release (`cut-next.mjs --wait-and-dispatch` prints a warning listing any open `.github/`
   PRs with auto-merge enabled before dispatch without modifying them).

Record the run ID before retrying any interrupted request. To run the full cut with
minimum freeze time and without weakening the exact-SHA gate, run
`node scripts/release/cut-next.mjs --wait-and-dispatch`: it waits (5 s poll)
for the exact `origin/main` head's `ci.yml` `gates_ok` push verdict (and
`platform-breakpoint.yml` when required by `scripts/ci/lanes.ts`), confirms
`origin/main` did not move (`tests/unit/scripts/nextRelease.test.ts`),
dispatches `release.yml` immediately, prints `APP MERGES OK` once `Reserve EVB
Viewer Next tag` succeeds (keeping `.github/` frozen), continues polling
`release.yml`, and prints `FREEZE OVER` only when `Verify and publish EVB
Viewer Next` succeeds (exiting non-zero on failure).

The protected Nightly environment signs and notarizes the macOS build.
Windows follows the repository publisher enrollment. Each package job checks
its update metadata against the final bytes. The publisher verifies five
build records, then checks all nine GitHub asset digests and the tag commit
both before and after publishing the prerelease. Check `/api/releases/next`,
GitHub Latest and the Electron feeds after publication. The Next endpoint
must select the new tag and the other feeds must keep their existing releases.

If an upload stops after creating a tag or draft, preserve it for inspection
and plan a fresh version. To withdraw a public release, add its full
`next-v` tag to `NUXT_RELEASE_WITHDRAWN_TAGS` on the landing service. Verify
the endpoint no longer selects it and deliver a higher known-good Next build.

### EVB Viewer Next CI lanes, breakpoints, and Windows artifacts

The declarative lane table in `scripts/ci/lanes.ts` (`CI_POLICY_MODE`,
currently `'desktop-focus'`) is the single source of truth for per-push,
breakpoint, daily, and release gates (`tests/unit/scripts/changedAreaClassifier.test.ts`
verifies workflow drift against `lanes.ts`, and `tests/unit/scripts/waitForExactShaCi.test.ts`
and `tests/unit/scripts/releasePolicy.test.ts` verify release-gate enforcement).
Flip `CI_POLICY_MODE` to `'full'` to end the shortcut across PRs, `main`, and
Stable/Android releases in one line.

- **Per push (PRs and `main` under `'desktop-focus'`):** platform-neutral
  `desktop/` diffs run full Linux `fmt`/`clippy`/`test` plus a fast cached
  Windows `cargo check` in parallel. Platform-sensitive diffs (`cfg(windows)`,
  `cfg(target_os = "macos"/"windows")`, `desktop/vendor/gpui_platform_*`,
  `Cargo.*`, toolchain files, `*.swift`, `desktop/scripts/package*.mjs`,
  `windows-dll-policy.mjs`, `build-report.mjs`, `desktop/updater/**`,
  workflow files) run all three desktop OSes plus `Desktop Native Windows Exe`.
  `native/**` diffs run `publication_policy` and `rust` (+ `scan_cleanup_catastrophe`
  when relevant) without pulling in Android, web/WASM, or Electron lanes.
- **Platform breakpoints (`.github/workflows/platform-breakpoint.yml`):** runs
  macOS clippy/tests, Windows clippy/tests, `Desktop Native Windows Exe`
  (`-O1` leaf over `-O2` deps on `windows-2025`, enforcing the Windows DLL
  allowlist), and unsigned `package.mjs --check-only` dry-runs across Linux,
  macOS, and Windows. Triggered every 2 hours on `main` (skipped when `main`
  HEAD already passed green), automatically before every Next Nightly via
  `cut-next.mjs --wait-and-dispatch`, and via `workflow_dispatch`. A red
  scheduled run syncs a public `ci-breakpoint-failure` GitHub issue and
  auto-closes it on the next green run.
- **How to get a Windows x64 executable on a branch (D25):** apply the
  `windows-exe` PR label or add `[windows-exe]` to the PR body (`[all-desktop-os]`
  for the full 3-OS matrix), dispatch `gh workflow run platform-breakpoint.yml --ref <branch>`
  to upload `evb-viewer-next-x86_64-pc-windows-msvc`, or run
  `pnpm run ci:offload -- --lane desktop-build --target win-x64`.
- **Daily full runs and Stable/Android release safety:** Android, web/WASM, and
  Electron lanes still run per push on their own sources, run in full daily on
  `main` (`ci.yml` `schedule` + `ci-nightly.yml`, syncing `ci-daily-failure`),
  and are enforced in full before any Stable, Electron Nightly, or Android
  release (`requireFullCiForDesktopFocus`). `release.yml`, `ci-nightly.yml`,
  `store-appx.yml`, and `offload.yml` stay on `windows-2022` with full thin-LTO
  `-O3` (`CGU=1`) release builds.
- **Partial checkouts and helper archives:** Any script executed from a sparse
  checkout or a `git archive` helper bundle (for example
  `scripts/release/wait-for-shared-build.mjs` in `release.yml`) must ship every
  relative module it imports in that same checkout or archive, or the job fails
  at runtime with `ERR_MODULE_NOT_FOUND`. `tests/unit/scripts/releasePolicy.test.ts`
  and `tests/unit/scripts/workflowSubsetClosure.test.ts` enforce transitive
  relative-import and cone-mode closure across every workflow sparse checkout,
  composite action, and `git archive` helper bundle.
- **Deferred rolling incremental desktop snapshots (Gain `#10`, not landed):**
  Branches `ci/gain-10a-incremental-writer` (`main`-push snapshot writer +
  1-entry pruner) and `ci/desktop-rolling-incremental-snapshot` (PR restore
  flip) are preserved on `origin` without PRs. Together they cache a single
  rolling leaf `evb-desktop` `incremental/` session (~358 MiB Linux, ~113 MiB
  Windows) while keeping `build/evb-desktop/` wiped so Cargo always invokes
  `build.rs` and `rustc`, targeting ~1m 15s neutral desktop PRs (3.7–4.1× faster
  leaf compile/check). Deferred because PR CI median is already ~5 min with
  background auto-merge and incremental state adds permanent cache-headroom and
  compiler-state maintenance risk. Reopen only if PR CI median stays above
  10 min for a week or CI begins blocking merges, and only with all guardrails:
  `main`-push-only writes, strict key covering `rustc -Vv` + target + profile +
  env + `Cargo.lock` + `gpui` vendor revision, zero retries/clean-fallbacks,
  clean non-incremental canaries (`schedule`, `workflow_dispatch`,
  `platform-breakpoint`, `ci-nightly`, `release`), `>= 1.5 GiB` repo cache
  headroom under 10 GiB (Linux-only if both don't fit), and three hosted proof
  runs before enabling PR restores (7a cold-vs-warm neutral PR, 7b deliberate
  type-error PR failing cleanly, 7c `build.rs` input edit rebuilding cleanly).
