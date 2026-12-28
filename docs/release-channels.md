# Stable, Nightly and EVB Viewer Next

As of 0.2.0, the native desktop app (`desktop/`) is the shipping desktop
release. Native Nightly currently ships only for Apple silicon Macs. In the
direct Mac app, Settings → Updates → Get Nightly versions chooses the feed.
Older builds without the switch need a manual install to opt in.
The legacy Electron release instructions below remain until the Electron app is
removed.

The legacy Electron desktop app has one installation and one update preference. In Settings → Updates,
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

Native Stable checks include the installed build's OS (`macos`, `windows` or
`linux`) and architecture (`x64` or `arm64`) as `os` and `arch` on
`/api/releases/latest`. These describe the binary, including under emulation.
The website ignores these fields and serves one shared Stable catalog, including
for older clients that omit them. Nightly endpoints are unchanged.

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

## Desktop app of a stable release

`release.yml` has a `desktop` input: `electron` (default) or `native`. Both
publish the same nine desktop file names, update files, Android files and Store
inputs. The Store edition stays on Electron.

- Rehearse without publishing: dispatch `release.yml` on protected `main` with
  `desktop=native`, `dry_run=true`, the `version` to package and optionally an
  older green `candidate_sha`. It signs five packages, checks all nine files and
  keeps them for seven days as `native-release-<version>-<attempt>`. It creates
  no draft or tag and writes nothing to the mirror.
- Release: the first native Stable is 0.2.0: `pnpm release -- minor --native`.
  Without `minor` the tool takes the next patch. In `cut-release.yml` the choice
  is `desktop=native`. To resume an unpublished native tag, pass
  `desktop=native` again; the default would rebuild it with Electron.
- When the web apps or the extension fail after the desktop release, never run
  `pnpm release -- minor` again: it would make a new minor. The failure prints
  the command for what is left, such as
  `pnpm release -- --resume-web v0.2.0 --skip-vercel`. `--dry-run` shows its plan.
- Every native release also carries `evb-viewer-native.json`. The last EVB Viewer
  Next offers the move to EVB Viewer only from a release that has this file.
  Never add it to an Electron release or remove it from a native one.
  Next asks its own feed again right before the move. A newer Next replaces the
  offer, and while that feed gives no answer Next does not move, for 14 days at
  most. Only a 503 with `x-evb-release-catalog: none-eligible` says that there is
  no Next; any other 503 is an outage. A newest Next
  that the reader skipped, or that did not start, does not hold the move back.
  On macOS the helper of Next installs it like any update, so an EVB Viewer that
  was there comes back if the new one ends before its first page. On Windows the
  setup and on Linux the package manager deletes the previous version, as in
  every update there.
- `latest-mac.yml` must not carry `minimumSystemVersion` yet, also not the one of
  0.2.1. `next-v0.1.638-nightly.20261225.5` and the native 0.2.0 refuse a Mac feed
  with it, so their readers could no longer update. Electron and the native app
  from 0.2.1 on accept it. The feed of 0.2.2 is the first that may carry it, and
  only once nobody has to come from those two versions. The value is a Darwin
  version, so macOS 14 is `23.0.0`.
- Way back: publish a version above the installed native one with
  `desktop=electron`, so 0.2.1 or higher after 0.2.0. A 0.1.x never replaces it.
  Installed native apps take it from the same update files on Windows and macOS.
  On macOS the native helper keeps the native app until Electron has run for 10
  seconds, because Electron cannot confirm its start. If it does not start, or
  closes sooner, the native app comes back. From then on Electron updates itself.
  A native version is confirmed at its first drawn page or Start page. The
  previous app goes only after the new one has passed its signature check again.
  Electron tells one kept original of a PDF. The native list cannot tell whether
  Electron dismissed that notice or wrote another one over it. So after a stay in
  Electron, the native app may name a kept version once more that the person has
  already dismissed there. A dismissal in the native app is final.
- Unsigned packages of a topic branch, for layout and Windows or Linux tests:
  `gh workflow run offload.yml --ref <branch> -f lane=desktop-package -f filter=<version>`.
  An installed macOS app refuses unsigned updates.

### What is checked before users get a release

For installed apps a Stable is offered once its GitHub release is public. While
it is still a draft, `release.yml` checks the exact list of files, each update
file (name, architecture, size, hash, oldest system), the draft's digests, and
the mirror copy, which it downloads as an installed app would. Right after the
promotion it does the same over GitHub and reads the website's answer. A failure
there names the next step.

The mirror keeps the four newest releases, the live one, the one before it, and
the last release of the previous version line that was live, so 0.1.637 stays
during 0.2.x. A release that was only staged does not count as live.
Old releases are removed only after the new one is live.

### Installed update checks

Use a fresh GitHub-hosted runner for each of `mac-arm64`, `win-x64`,
`win-arm64`, `linux-x64` and `linux-arm64`. The command requires a manual
workflow dispatch in the canonical repository. It refuses an existing install,
profile, update cache or receipt. A runner that cannot open and control the
installed reader window cannot supply evidence. Keep downloads in a separate
step from the app check.
Pass no GitHub token, signing credentials, private feed or custom CA to the app.
On Mac set `EVB_MACOS_DEVELOPER_TEAM_ID` from the repository variable. The
check uses the signed app in Applications without an administrator helper.
Linux uses the installed DEB and a real polkit prompt on a disposable display.

1. **Before promotion**, verify both aggregate artifact IDs, digests and release
   markers against the same candidate commit. Fetch the current public Stable
   and, on Mac, the current newer native Nightly from public releases. Verify
   their asset digests. Keep each package in its own directory with the matching
   marker for each paired build and the matching updater ZIP for each Mac DMG.
   Run the following command with the paths for the runner's architecture.
   Append `--nightly "$nightly_dmg" --nightly-version "$nightly_version"` on
   Mac when that route is available.

   ```sh
   node scripts/release/rehearsal/installedUpdate.mjs \
     --system "$system" --commit "$candidate_sha" \
     --outgoing "$paired_0_1_999" --public "$public_installer" \
     --public-version "$public_version" --incoming "$candidate_installer" \
     --version "$candidate_version" --receipt "evidence/$system.json"
   ```

   The installed 0.1.999 reader checks the public feed, defers the offer,
   checks again, downloads, installs and restarts. A second session is
   interrupted with unsaved edits and the exact candidate installer replaces
   the public build. This tests recovery into a draft that the public feed
   cannot offer yet. On Mac the same checks cover the Nightly choice, plus a
   separate switch from the current public Stable to Nightly.
2. **Before every Stable, check Windows all users with elevation separately.**
   Use a disposable clone of a Windows test machine, never the original.
   In a signed-in interactive session install 0.1.999 for all users, make
   unsaved edits, accept the public update and approve UAC. Verify the running
   version and machine registration, restored drafts, settings, Save and a
   second launch. Check replacement with the candidate as well. Record both
   package hashes, versions and the result. Hosted Windows receipts cover
   only `current user` and explicitly exclude `all users, with elevation`.
3. **After publication**, replace `--outgoing "$paired_0_1_999"` with `--live`,
   omit the Nightly arguments and use a fresh runner and receipt. Pass the
   previous Stable as `--public` and the published build as `--incoming`, with
   its marker alongside it. This proves the actual public offer,
   download and restart from the previous Stable to the newly published one.

For every route the check compares the staged download where applicable,
installed files and runtime identity. It checks two unsaved notes, unchanged
originals, settings and update choice, then saves and reopens both PDFs.
Only a completed run writes a receipt. Require the expected routes, commit,
system and SHA-256 of each package (including each Mac ZIP) before using
that evidence. Missing or stale receipts leave that system unverified.

### Withdraw a release

Withdraw first and look for the cause later. The example withdraws `v0.2.0` in
favor of `v0.1.637`.

1. On the landing service, in the production environment, set
   `NUXT_RELEASE_WITHDRAWN_TAGS` to its old value plus `v0.2.0`. Set
   `NUXT_RELEASE_STABLE_TAGS` to `v0.1.637`, and clear `NUXT_RELEASE_CANARY_TAG`
   and `NUXT_RELEASE_CANARY_PERCENT`. `v0.1.637` must stay public and must not be
   in the withdrawn list.
2. Deploy the website, because it reads these values only when it is built:
   `pnpm run deploy:landing:prod`.
3. Check that this prints `v0.1.637` several times in a row:
   `curl -fsS https://evb-viewer.com/api/releases/latest | jq -r .release.tag`.
   Check the download page too.
4. Leave the GitHub release, its files and the mirror alone. Apps ask the website
   first, so the mirror's `stable.json` offers nothing. Deleting the release does
   not replace step 1: the website can use a stored release list for a while.
   Direct links to the files keep working.
5. Release a repaired higher version, 0.2.1 or later. Then set
   `NUXT_RELEASE_STABLE_TAGS` to that tag or clear it, keep `v0.2.0` withdrawn,
   and deploy again.

This stops new offers. Electron 0.1.637 also asks again before it installs a
downloaded copy, and drops a withdrawn one. It still installs the copy if the
website does not answer, or offers no release at all, which is why `v0.1.637`
must stay eligible. An installed 0.2.0 is not called back and never goes down.
Only the higher version reaches those users.

Rehearse this with the real updater of 0.1.637 on a private feed (needs
`node_modules` and the tag; it touches no release and closes its feed):
`node --import tsx scripts/release/rehearsal/stableSwitchRehearsal.ts <new-dir>`.

### Update drills on a private feed

A drill uses packages that trust only a feed on the same computer. They carry
versions `999.0.1` to `999.0.65535`, higher than any release, which every release
path refuses, and released apps contain neither the address nor the certificate.
Run these from a checkout with `node_modules` and `openssl`:

1. Create the certificate once. It lasts 14 days and prints its public half:
   `CA=$(node --import tsx scripts/release/rehearsal/privateFeed.ts --tls <tls-dir>)`.
   Keep `<tls-dir>` private and outside the checkout.
2. Build each version against it:
   `gh workflow run offload.yml --ref <branch> -f lane=desktop-package -f target=<win-x64|win-arm64|linux-x64|linux-arm64> -f filter=999.0.1 -f drill_ca="$CA"`.
   Runs for the same target cancel each other, so wait for one before the next.
   Download the artifact into a directory of its own.
3. Write `catalog.json`, with directories relative to it:
   `{"releases":[{"tag":"v999.0.1","dir":"1","publishedAt":"2026-12-25T10:00:00Z"}],"policy":{"stableTags":["v999.0.1"]}}`.
4. Start the feed:
   `node --import tsx scripts/release/rehearsal/privateFeed.ts --work <new-dir> --tls <tls-dir> --catalog catalog.json --http-port 47311 --https-port 47312 --seconds 14400`.
   It listens on `127.0.0.1` only. For a test computer without a checkout, run
   it elsewhere and forward both ports under the same numbers:
   `ssh -N -R 47311:127.0.0.1:47311 -R 47312:127.0.0.1:47312 <test-host>`.
5. Change the percentage, withdraw a release or break a source while it runs:
   `curl -H "Authorization: Bearer $(cat <new-dir>/control.token)" -H 'Content-Type: application/json' -d '{"policy":{"canaryTag":"v999.0.2","canaryPercent":100}}' http://127.0.0.1:47311/control/state`.
   `{"policy":{"withdrawnTags":["v999.0.2"]}}` withdraws one. `requests.json`
   in `<new-dir>` lists every request after the feed stops.

An Electron version takes part over port 47311. Build one with
`scripts/release/rehearsal/predecessorFeedConfig.mjs build --sha v0.1.637 --version <x.y.z> --origin http://127.0.0.1:47311 --target win-x64 --work-dir <new-dir>`
on a computer of that platform: `0.1.637` as the installed version, or a higher
drill version to test the way back.

#### Windows rehearsal with a different administrator at the UAC prompt

Run this case on a disposable Windows machine with UAC enabled. The hosted
`second-administrator` test covers a scheduled task in session zero. This case
keeps setup in the interactive session even when another account approves it.

1. Install a per-user copy in a different folder for each test account. Keep
   Bob (administrator) signed in and switch to Alice (standard user) so both
   registry hives stay loaded. Leave a test document in each app folder and
   close both apps. Record each SID. Compare the following keys before setup,
   after interruption and after completion.
   Read each account under `HKEY_USERS\<SID>\Software` in the 64-bit view.
   Use `b68c769c-a90b-5bb3-99a0-27aba9c7c4f1` for `<id>`.
   - `<id>` and `Microsoft\Windows\CurrentVersion\Uninstall\<id>`
   - `<id>-setup` including subkeys, and the EVB entries in
     `Microsoft\Windows\CurrentVersion\RunOnce`
2. As Alice, start setup for all users. Have Bob approve the UAC prompt on
   Alice’s desktop. Confirm the elevated installer runs as Bob in Alice’s
   session. Interrupt it while it unpacks into the new staging folder.
3. Before either user signs out, verify that the `User` value under
   `HKLM\Software\<id>-setup` names Alice’s SID. Only Alice should have the
   `!<id>-setup-all` notice with `--evb-unfinished=all`. Both per-user
   installations must still be intact.
4. Repeat setup to completion with the same approval. Check that the all-users
   copy opens, Alice’s notice and per-user registration are gone and both test
   documents remain. Compare Bob’s installation, repair record and RunOnce
   entries with the original snapshot at both checkpoints. They must be unchanged.

## Native EVB Viewer Nightly

This installer replaces EVB Viewer and uses its profile. Back up your work
before testing. For a manual install on macOS, replace the installed app,
since Stable 0.2.0 can mistake a separate Nightly in
`~/Applications` for a Stable update and get stuck opening it.
A build made before the native Nightly updater was included also needs
a manual install of its successor, even if that successor is Stable.

Deploy the landing site separately before publishing the first build with
this updater. The build and publish commands do not deploy the site.
A dated build of EVB Viewer checks both Stable and
`/api/releases/native-nightly?platform=mac` (Apple silicon) or
`/api/releases/native-nightly?platform=all` (Windows and Linux). The Mac
answer requires the DMG, ZIP and update metadata. The other answer requires
all nine desktop files, so a Mac-only release cannot hide a full release.
To withdraw a build, include its complete `native-v…` tag in
`NUXT_RELEASE_WITHDRAWN_TAGS`.

The app chooses the higher eligible version and checks again before installing.
For example, `0.2.3` replaces `0.2.3-nightly.20261228.3`. An explicit Mac
Nightly preference survives a Stable update. Without an explicit choice the
running version determines the default. Turning off Nightly never downgrades
an installed build.

From an up-to-date checkout of protected `origin/main`, keep main fixed and run
`node scripts/release/cut-next.mjs --native-nightly --build`. The default is
Apple silicon only. Append `--platforms all` to include both Windows and Linux
architectures. The command sets `channel=nightly`, `native_nightly=true` and
`platforms=mac` or `all`. It starts packaging in parallel with push CI and
the platform breakpoint. Resume app merges at `APP MERGES OK` after tag
reservation. Keep `.github/` frozen and the shared release lock in place
through draft creation (`FREEZE OVER`).

At `FREEZE OVER`, give the tester the draft at once, with the tests known to
fail on its commit. Do not wait for push CI:
`gh release download native-v<version> -p '*.dmg' -D ~/Downloads`.
Test the signed, notarized Mac installer from the draft, including opening
existing documents and checking the profile. Leave a rejected draft private
and cut a fresh number. To publish an accepted build, run
`node scripts/release/cut-next.mjs --native-nightly --publish <version>`
with the version printed by the build, for example `0.2.1-nightly.20261226.10`.

A Mac-only build (`platforms=mac`) publishes on evidence from its exact commit:

- One of two macOS jobs is green: the breakpoint's
  `Desktop Native & Package Dry-Run (macOS)`, or push CI's
  `Desktop Native (aarch64-apple-darwin)` if it tested the whole workspace.
  Both run the same Clippy and the desktop tests that need no engine; tests with
  the real engine run on Linux and Windows only. When little has changed since
  the last green run on `main`, push CI tests only `evb-desktop`
  (`DESKTOP_CRATES` in its log). The gate then waits for the breakpoint job. The
  rest of both runs may be red or unfinished.
- `Start, open and save in the signed Nightly` is green. It runs in
  `release.yml` after the draft, on a clean hosted Mac. If it fails by chance,
  rerun it with `gh run rerun <run-id> --failed`.
- No save or recovery test has failed on any system and no save lane is red. A
  desktop or Rust lane also blocks when its tests crashed or its log counts more
  failures than it names.

Every other red or missing lane, including all of push CI, goes into the release
notes under "Failed on this commit" or "Not run on this commit".

A build of all platforms requires successful push CI and a green platform
breakpoint on the tagged commit. For both kinds, publication checks the selected
platforms, release ID, commit, version, names, sizes and SHA-256 digests against
that build's 30-day `native-release-<version>` artifact and respects
`NUXT_RELEASE_WITHDRAWN_TAGS`.

Tags use `native-v<next-patch>-nightly.YYYYMMDD.N`. Slots 1 through 99 reset
each UTC day, independently of Electron and Next. GitHub marks the release as
a prerelease and leaves Latest unchanged. No mirror, Android, Store or web
publication runs.

## Standalone EVB Viewer Next

Next installs alongside the Electron app. It has its own profile and accepts
only Next updates. Keep Stable, Electron Nightly, Android, mirrors and Store
separate. The shared release workflow permits one run at a time.

For the private installation and recovery rehearsal, dispatch `release.yml`
on protected `main` with `channel=nightly`, the exact green `candidate_sha`,
`dry_run=true` and `native_drill=true`. Leave the version and tag blank and
both `android` and `publish_next` off.

For a live Next release, use `next-v<next-patch>-nightly.YYYYMMDD.N` (sequence
starts at 1 each UTC day; failed attempts, abandoned drafts, withdrawn releases
and tags reserve their slots independently of Electron). Use an up-to-date
`origin/main` checkout and run the four steps in order:

1. **Merge to `main`.** Optional read-only check:
   `node scripts/release/cut-next.mjs --plan`.
2. **Build the draft and run the breakpoint in parallel:**
   `node scripts/release/cut-next.mjs --build [--sha <sha>]`.
   This checks the shared release lock, waits for the exact `origin/main`
   head's `ci.yml` `gates_ok` push verdict, confirms `origin/main` did not move,
   starts `platform-breakpoint.yml` if no green or running breakpoint exists on
   that SHA (without waiting for it), warns about open `.github/` auto-merge
   PRs, and dispatches `release.yml` (`channel=nightly`, `publish_next=true`,
   `candidate_sha`, `version`).
    - **Full freeze (Phase 1):** Keep `main` fixed until `Validate release target
and credentials` and `Reserve EVB Viewer Next tag` succeed (`APP MERGES OK`);
      app/code merges may then resume.
    - **`.github/` freeze (Phase 2):** Keep `.github/` unchanged until `Verify
and draft EVB Viewer Next` (`draft_next`) finishes (`FREEZE OVER`),
      reinforced on PRs by `Publication Policy`
      (`scripts/release/live-release-freeze.mjs`, also exposed as
      `cut-next.mjs --assert-no-live-release-in-flight`). `draft_next` verifies
      all five signed legs, uploads the nine assets to a draft prerelease, checks
      all nine GitHub digests and the tag commit, and uploads the 30-day
      `next-release-<version>` JSON manifest artifact. Because the tag and draft
      already exist and publication uses a local `gh` login rather than a
      workflow token, `.github/` freezes end as soon as the draft is ready.
3. **Hands-on check on the draft's files.** Test the exact signed installers
   from the draft release while `platform-breakpoint.yml` finishes. If a build
   is rejected, leave the draft unpublished (it only uses up its number) and
   build a fresh version.
   If only the breakpoint failed, rerun it with `gh run rerun <run-id> --failed`
   and publish once it is green; the draft stays valid. If the build run itself
   failed after it created the draft, do not rerun it: build a new version.
4. **Publish by one local switch:**
   `node scripts/release/cut-next.mjs --publish <version>` (uses your local `gh`
   login, no workflow run). It refuses unless the `release.yml`
   `workflow_dispatch` build on `main` succeeded at the tag SHA, push CI and
   `breakpoint_ok` are green on that SHA, the tag points at that SHA, exactly
   one draft prerelease exists for the tag whose nine assets match the build
   manifest (name, size, digest) and `nativeInstallerNames`, the version is not
   withdrawn and is higher than every already published Next version, and no
   live release run is active. It then flips `draft=false`, `prerelease=true`,
   `make_latest=false` and re-verifies with the shared verifier. Repeating
   `--publish` on an already published version makes no changes.

Check `/api/releases/next`, GitHub Latest and the Electron feeds after
publication. To withdraw a public release, add its full `next-v` tag to
`NUXT_RELEASE_WITHDRAWN_TAGS` on the landing service and publish a higher
known-good Next build.

### EVB Viewer Next CI lanes, breakpoints, and Windows artifacts

The declarative lane table in `scripts/ci/lanes.ts` (`CI_POLICY_MODE`,
currently `'desktop-focus'`) is the single source of truth for merge, `main`,
breakpoint, daily, and release gates (`tests/unit/scripts/changedAreaClassifier.test.ts`
verifies workflow drift against `lanes.ts`, and `tests/unit/scripts/waitForExactShaCi.test.ts`
and `tests/unit/scripts/releasePolicy.test.ts` verify release-gate enforcement).
Flip `CI_POLICY_MODE` to `'full'` to run the complete set on pull requests
again, in one line.

- **Pull requests (merge gate):** a pull request runs the lanes its paths
  select, except those marked `afterMerge` in `lanes.ts`. Its `gates_ok` covers
  lint, types, Rust tests, Linux desktop tests and Clippy, a Windows desktop
  `cargo check`, unit tests, save integration and Landing. A `native/**` diff
  runs `publication_policy` and `rust` (+ `scan_cleanup_catastrophe` when
  relevant).
- **`main` (complete set):** every push to `main` runs every lane its paths
  select, over the whole range since the last green push run
  (`scripts/ci/push-diff-base.sh`): also macOS and Windows desktop tests, the
  Windows executable, the desktop tests that need the real engine
  (`scripts/ci/run-desktop-engine-tests.mjs`), Strict Build, Electron and browser tests, scan export
  oracles, Windows PDF replacement and Android. Runs queue and are not
  cancelled; a pending run that a newer push replaces is covered by the newer
  one. A failed lane fails the run, which starts the repair agent.
- **Complete set on a pull request:** add the `full-ci` label, then push,
  reopen or mark the pull request ready (a label alone starts no run). For one
  run without a label: `gh workflow run ci.yml --ref <branch>`.
- **Release CI** requires a green `ci.yml` push on `main` for Nightly and Next.
  Stable also accepts a successful `workflow_dispatch` run on any branch in
  this repository at the exact candidate SHA, with a successful `gates_ok`.
  A writer can run `gh workflow run ci.yml --ref <branch>` before merging.
  Dispatch selects every lane, so one run also satisfies the desktop-focus
  full CI gate. Both gates compare the entire `.github/` tree, the CI classifier,
  lane policy and release verifier, including their relative imports, with
  protected `origin/main`. A difference or Git error blocks the dispatch.
  The SHA must still be an ancestor of `origin/main` at release.
  Pull request runs and pushes to other branches never qualify.
  Before a Stable cut, stop arming pull requests with `full-ci`. Let running
  full suites finish or cancel their Mac jobs (the enclosing run if needed).
  Cancel superseded `main` CI runs to free Mac runners. Keep the exact candidate
  run and all release prerequisites. Cancelled checks never count as passes.
- **Platform breakpoints (`.github/workflows/platform-breakpoint.yml`):** runs
  macOS clippy/tests, Windows clippy/tests, `Desktop Native Windows Exe`
  (`-O1` leaf over `-O2` deps on `windows-2025`, enforcing the Windows DLL
  allowlist), and unsigned `package.mjs --check-only` dry-runs across Linux,
  macOS, and Windows. Triggered daily on `main` (skipped when `main`
  HEAD already passed green), started in parallel with Next builds by
  `cut-next.mjs --build` (and required green by `cut-next.mjs --publish`), and via `workflow_dispatch`. A red
  scheduled run syncs a public `ci-breakpoint-failure` GitHub issue and
  auto-closes it on the next green run.
- **How to get a Windows x64 executable on a branch (D25):** dispatch
  `gh workflow run platform-breakpoint.yml --ref <branch>` to upload
  `evb-viewer-next-x86_64-pc-windows-msvc`, or run
  `pnpm run ci:offload -- --lane desktop-build --target win-x64`.
- **Daily full runs and Stable/Android release safety:** Android, web/WASM, and
  Electron lanes run after each merge on their own sources, run in full daily on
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

## Updates of the native app on Linux

The native app installs its own deb after an administrator password (D18 in
`docs/gpui-migration.md`). It needs no update file, signing key or repository:
the release entry on GitHub must hold the asset
`EVB-Viewer-<version>-<amd64|arm64>.deb` (`EVB-Viewer-Next-` for Next) with its
size and SHA-256 digest, as every release already does. The Debian version must
be the release version with `~` for the first `-`.

GitHub must be reachable. Unlike macOS and Windows, Linux never uses the digests
that the website relays, because root would install a deb on their word alone.

Electron versions, up to and including 0.1.637, have no updater on Linux. Their
users install the first native deb by hand once. Say so in its release notes.

A new dependency is installed with the update. The update never removes a
package, so a deb that conflicts with an installed package leaves the old
version in place and asks for an install by hand.
