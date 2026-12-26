# The last Electron app

The desktop app of EVB Viewer is the native one in `desktop/`. The Electron app
was removed from `main`. It is kept so that it can ship again if the native app
has to be taken back, and because the Microsoft Store package is still built
from it.

## What is kept

| Name | Kind | Purpose |
| --- | --- | --- |
| `electron-last` | tag, never moved | The Electron app as it was when `main` dropped it. |
| `electron` | protected branch | Fixes, Store packages and a release of the Electron app. |

The branch starts at `v0.2.0` (`766ec64ee4`). That commit holds the whole
Electron app with its lockfile, signing and Store tooling, and the repairs of
the installer and the updater that the last 0.1.x lacks. Later commits on `main`
changed nothing the Electron app needs.

The tag must not start with `v`, which starts release tooling. The branch keeps
its own `release.yml`, `store-appx.yml`, tests and lockfile. It takes security
fixes by pull request and is never merged into `main`.

## How the branch differs from `v0.2.0`

GitHub runs a dispatched workflow from the chosen ref, so the branch releases
without touching `main`. Its gate accepts `refs/heads/electron` instead of
`refs/heads/main`, wants the commit on that branch and asks for its green full
CI there. It refuses a native release, so the two branches cannot be mixed up.
A dry run accepts the `version` to package. It creates a temporary draft and a
mirror folder of its own, and removes both.

The release tag `vX.Y.Z` is shared by both branches. Before a version is chosen,
compare it with every published stable release, not only with the tags reachable
from `electron`.

## Shipping a higher Electron version

Installed apps accept only a higher version, so the way back is always a new
release. Never republish or edit an old one, and never add
`evb-viewer-native.json` to an Electron release.

1. Stop native releases and withdraw the bad one from selection.
2. Commit the fix, if there is one, to `electron` and wait for its CI.
3. Rehearse with a `version` higher than the last native stable release:

   ```sh
   gh workflow run release.yml --ref electron -f channel=stable -f desktop=electron -f dry_run=true -f version=<x.y.z>
   ```

4. Dispatch it again without `dry_run`, with the same `version` and the
   `candidate_sha`.
5. Update an installed native app on macOS, Windows and Linux and open a document
   that the native app saved.

Two things a dry run does not show:

- GitHub may refuse to let the workflow create the tag, because the branch's
  workflow files differ from those on `main`. Then the owner pushes the tag of
  that commit and dispatches the workflow on it, with `tag`.
- An Electron release from this branch has no Android files. Android offers no
  update until the next release from `main` that has them.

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

These checks stay on `main` and take the old app from its release tag, so they
need no Electron source here:

- `scripts/release/rehearsal/stableSwitchRehearsal.ts` runs the update code of a
  released Electron version against a private feed: the native release, its
  withdrawal and the way back.
- `scripts/release/rehearsal/predecessorFeedConfig.mjs` builds an installable old
  version for that feed.
- `scripts/release/roundtrip` and `desktop/scripts/old-reader` let the frozen file
  code of the old app and the native app read each other's work in CI.

See [Release channels](release-channels.md).
