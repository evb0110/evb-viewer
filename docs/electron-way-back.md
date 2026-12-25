# The last Electron app

The desktop app of EVB Viewer is the native one in `desktop/`. The Electron app
was removed from `main`. It is kept so that it can ship again if the native app
has to be taken back, and because the Microsoft Store package is still built
from it.

## What is kept

Both are created once, on the last green `main` commit before the removal:

| Name | Kind | Purpose |
| --- | --- | --- |
| `electron-last` | tag, never moved | The exact state the removal started from. |
| `electron` | protected branch from that tag | Fixes, Store packages and a release of the Electron app. |

The tag must not start with `v`, which starts release tooling. The branch keeps
its own `release.yml`, `store-appx.yml`, tests and lockfile. It takes security
fixes by cherry-pick and is never merged into `main`.

## Why the branch needs its own release gate

GitHub runs a dispatched workflow from the chosen ref, so the branch can release
without touching `main`. The gate it inherits would refuse, because it:

1. accepts only `refs/heads/main` or a `vX.Y.Z` tag;
2. requires the commit to be reachable from `main`;
3. requires a green full `ci.yml` push run of that commit on `main`;
4. refuses anything but a `main` candidate while `EVB_ANDROID_RELEASE_ENABLED`
   is `true`.

Make these changes on the `electron` branch right after it is created:

- `release.yml`, `cut-release.mjs`, `wait-for-exact-sha-ci.mjs`: use
  `refs/heads/electron` wherever the gate, the ancestry checks and the CI
  verdict name `main`. Dry runs then work from the branch as well.
- `release.yml`: build the Electron desktop app only. Leave the Android step off
  and do not change the repository variable. The Android and web apps keep
  coming from `main`.
- `ci.yml`: run on pushes to `electron`, so the exact commit gets a verdict.
- Keep `desktop: electron` as the default.

The release tag `vX.Y.Z` is shared by both branches. Before a version is chosen,
compare it with every published stable release, not only with the tags reachable
from `electron`.

## Shipping a higher Electron version

Installed apps accept only a higher version, so the way back is always a new
release. Never republish or edit an old one.

1. Stop native releases and withdraw the bad one from selection.
2. Commit the fix, if there is one, to `electron` and wait for its CI.
3. Dispatch `release.yml` on `electron` with `dry_run=true`.
4. Dispatch it again with `candidate_sha` and a `version` higher than the last
   native stable release.
5. Update an installed native app on macOS, Windows and Linux and open a document
   that the native app saved.

A native fix follows from `main` with a version higher than that one.

## Microsoft Store

`store-appx.yml` checks out a published release tag and takes that release's
`release-shared-build.tar`. A native release has no renderer in that archive, so
the Store can only be built from a tag released from Electron: the last Electron
stable release, or a later one from the `electron` branch. Dispatch it on the
branch:

```sh
gh workflow run store-appx.yml --ref electron -f ref=<Electron release tag>
```

GitHub offers a workflow for dispatch only while the file is also on the default
branch. `main` therefore keeps a small `store-appx.yml` with the same inputs. It
builds nothing and refuses a run from `main`.

## Updates from an old Electron version

The release drill still checks an installed Electron app that updates to the
native one. `scripts/release/rehearsal/predecessorFeedConfig.mjs` stays on `main`
for it, together with `@electron/asar`. See
[Release channels](release-channels.md).

## Prove once before the removal merges

- [ ] `electron-last` and `electron` exist, the branch is protected, and its
      gate changes are in place.
- [ ] A dry run of `release.yml` from `electron` produces signed packages.
- [ ] An installed native app updates to a higher Electron version on macOS,
      Windows and Linux, with settings, recent files and unsaved work intact.
      No existing drill covers this direction, nor Electron to native.
- [ ] `store-appx.yml` builds both architectures from `electron`.
- [ ] A native stable release is public and quiet.
