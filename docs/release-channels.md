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
`candidate_sha` and `version` from the plan. Leave `tag` blank and all other
switches off. Keep main fixed through validation and hold workflow changes
until tag creation. Record the run ID before retrying any interrupted request.
To minimize the freeze window without weakening the exact-SHA gate, run
`node scripts/release/cut-next.mjs --wait-and-dispatch`: it waits (5 s poll)
for the exact `origin/main` head's `ci.yml` `gates_ok` push verdict, confirms
`origin/main` did not move, dispatches `release.yml` immediately, and prints
`FREEZE OVER` once `Validate release target and credentials` passes.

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

### EVB Viewer Next PR CI and Windows artifacts

- Platform-neutral `desktop/` PRs (changes confined to `desktop/src/**/*.rs` or
  `desktop/tests/**/*.rs` without platform path tokens or `target_os` /
  `cfg(windows)` / `cfg(unix)` / OS-crate references) run full Linux
  `fmt`/`clippy`/`test` plus a fast cached Windows `cargo check --all-targets`.
- Platform-sensitive `desktop/` PRs (Cargo manifests, lockfiles, `desktop/vendor/**`,
  `desktop/updater/**`, `desktop/scripts/**`, `desktop/build.rs`, embedded
  external inputs, deleted files, or platform-gated `.rs` files) and every
  `main` push run all three desktop OSes plus `Desktop Native Windows Exe`
  (`evb-viewer-next-x86_64-pc-windows-msvc`). PR and `main` CI desktop Windows
  jobs (`desktop_native`, `desktop_native_windows_exe`, and `warm-ci-caches.yml`)
  run on `windows-2025` for fast cache extraction, with `Desktop Native Windows Exe`
  compiling `evb-desktop` at `opt-level=1` over `-O2` dependencies (`LTO=off`,
  `CGU=16`) for functional `bgk-win11` D25 checks. `release.yml`, `ci-nightly.yml`,
  `store-appx.yml`, and `offload.yml` stay on `windows-2022` and keep full
  thin-LTO `-O3` (`CGU=1`) release builds across all five targets.
- To request the PR-built `evb-viewer-next-x86_64-pc-windows-msvc` artifact on
  a platform-neutral PR (for `bgk-win11` D25 checks), either apply the
  `windows-exe` PR label or include `[windows-exe]` in the PR body. Use the
  `all-desktop-os` label or `[all-desktop-os]` body token for the full 3-OS
  matrix on a neutral PR, or dispatch `pnpm run ci:offload -- --lane desktop-build --target win-x64`
  from a pushed topic branch.

### Desktop-focus CI shortcut (`DESKTOP_FOCUS`)

During the EVB Viewer Next (GPUI) desktop parity programme, `.github/workflows/ci.yml`
sets a single top-level switch: `DESKTOP_FOCUS: 'true'`.

- **Per-push PR and `main` gating:** `desktop/**` edits run `desktop_native`
  (platform-scoped on PRs per the rule above, full 3-OS + Windows Exe on `main`);
  `native/**` edits run `publication_policy` and `rust` (+ `scan_cleanup_catastrophe`
  when `evb-scan-cleanup` is affected) without pulling in Android, web/WASM, or
  Electron lanes; `docs/**` edits run markdown link lint + publication policy;
  touched TypeScript files run their own lint, typecheck, and unit suites.
- **Android, web, and Electron lanes:** still run per push whenever their own
  sources (`android/**`, `app/**`, shared web `packages/**`, `electron/**`) change,
  run in full every day on `main` via `ci.yml`'s `schedule` trigger (which ignores
  `DESKTOP_FOCUS`) alongside `ci-nightly.yml`, and always run in full before any
  Stable, Electron Nightly, or Android release.
- **Stable and Android release safety:** while `DESKTOP_FOCUS: 'true'` is set at
  the candidate commit, `release.yml` (`gate` job) refuses live Stable, Electron
  Nightly, and Android releases unless an exact-SHA full `ci.yml` run
  (`workflow_dispatch` or `schedule`) passed `gates_ok` on that commit. EVB Viewer
  Next (`publish_next=true`) and rehearsals keep using `main`'s exact-SHA push
  `gates_ok` verdict directly. A red daily scheduled run automatically opens or
  comments on a `ci-daily-failure` GitHub issue with only public facts (run URL,
  failing job names, and commit range since the last green daily run), blocking
  the next Stable release (not Next desktop work), and automatically closes any
  open `ci-daily-failure` issue on the next green scheduled run.
- **How to undo:** flip `DESKTOP_FOCUS: 'true'` to `DESKTOP_FOCUS: 'false'` in
  `.github/workflows/ci.yml` (one line) to restore full cross-product gating on
  `native/**` pushes and normal `push`-verdict Stable cutting.
