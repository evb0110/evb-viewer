# Visual review

Run `pnpm run visual:review` from the repository root after [development setup](../CONTRIBUTING.md#development-setup).
Install the project's Chromium once with `pnpm exec playwright install chromium`.
The command starts the local browser app, drives real controls using repository
fixtures and prints the path to an offline gallery. The default covers every
catalogued state in English on a wide, light desktop.

## Choose what to inspect

```sh
# Preview the exact selection without starting the app.
pnpm run visual:review --list --states=crop,print-error --profiles=wide,phone

# Inspect the Nöldeke scan and its page strip with the default reading view.
pnpm run visual:review --states=book --profiles=wide,dark,phone

# Compare a keyboard menu, search highlight and error state across displays.
pnpm run visual:review --states=tools,search,print-error --profiles=all

# Compare normal and large controls at the same width in every shipped language.
pnpm run visual:review --states=settings,combine-ready,ocr --profiles=narrow,large --locales=all

# Inspect the first viewport and then the language picker and recognition options.
pnpm run visual:review --states=ocr,ocr-languages,ocr-options --profiles=phone --locales=all

# Inspect an individual capture again.
pnpm run visual:review --states=crop --profiles=contrast --locales=fr
```

`--states`, `--profiles` and `--locales` take comma-separated IDs or `all`.
The selection expands to every combination in catalog order. Use `--list`
to check its size first. For a full sweep, build once, then run
`pnpm run visual:review --prebuilt --profiles=all --locales=all`.
Each case uses a fresh browser context, so a full sweep can take tens of minutes.

The [state catalog](../scripts/visual-review/states.ts) covers the start screen,
settings, file queues, a password prompt, reading, keyboard menus, page selection,
search hits and misses, annotation replies, text review, cropping, print options
and validation, OCR setup, languages, recognition options and scan cleanup. The [profiles](../scripts/visual-review/plan.ts)
cover light and dark themes, forced colors, desktop width and interface scale,
and portrait and landscape touch layouts. The Arabic search checks document
content independently of the language of the controls.

## Review the evidence

Open `index.html` in the printed folder. You can move the folder as a unit or
give it to an agent. Every path inside the bundle is relative. By default
it lives in the ignored `.devkit/visual-review/` directory. Use `--out DIR`
to name a new directory. Existing directories are never overwritten.

1. Read the summary and inspect failures and notes first. A failed state gets
   its own entry and, when available, a diagnostic PNG under `failures/`.
2. Scan `sheets/` for outliers. Each sheet holds at most nine labeled images.
   Multiple locales share a sheet for the same state and profile. With one
   locale, compare profiles of the same state or scan an overview of states.
3. Open the original PNG in `images/` before judging alignment or readability.
   Check the task suggested for each image. Look for hidden focus or selection,
   lost labels, stray overlays, blank pages and misaligned highlights.
   Use the accessibility tree to distinguish a missing control from one that
   exists but no longer paints.
4. Report the stable ID, what was expected, what is visible, and the affected
   area. Use the **Reproduce** command to isolate a case. Confirm any proposed
   defect in the app and add a focused assertion when the behavior is clear.

`manifest.json` records the checkout and dirty flag, renderer, selected profile,
locale, fixture paths, review prompt, rerun command, SHA-256 hashes of the
actual PDF inputs and PNGs, notes and sheet membership. Notes include
renderer diagnostics, viewer invariant violations, possible clipping of
controls and input placeholders, and regions that scroll vertically inside
another scrolling region.
They are hints. A successful capture can still contain a visual defect.

## Compare two runs

```sh
pnpm run build
pnpm run visual:review --prebuilt --states=print,crop --profiles=wide,contrast --out .devkit/before
# Change the UI, then rebuild the production app.
pnpm run build
pnpm run visual:review --prebuilt --states=print,crop --profiles=wide,contrast --compare .devkit/before
```

The gallery pairs changed originals with the new screenshots. The manifest
reports the exact changed pixel count, largest channel difference and inclusive
pixel bounds from the top left. Small rasterization differences can occur even
on the same machine. The gallery groups differences of just 1/255 separately
unless the capture also has a warning. These still count as changed images.
Pixel changes alone do not fail the command.

The command exits nonzero if a capture fails or a requested comparison cannot
be made. It checks matching IDs, baseline hashes, platform and architecture,
Chromium version, server mode, pixel density, profile, fixture paths and PDF hashes.
A subset can be compared with a larger run. Use the same machine, fonts and
fixture contents. The checkout revision describes the source tree when the
command ran. With `--prebuilt`, rebuild after edits to avoid capturing stale output.

## Extend coverage

Add a state with a unique, filename-safe ID, a review prompt and a function
that uses Playwright input and returns the locator proving the state is ready.
Use the locale messages for accessible names. Declare the starting PDF or
additional fixture files. Account for commands that move into the overflow
menu. Run the state on desktop and touch profiles and repeat it in another
locale. Add a profile for a reusable display condition. The locale list comes
from the application.

Capture waits for app and document readiness, the state locator, fonts and
matching consecutive screenshots. It parks the pointer, hides or freezes
text carets, hides the development feedback widget and uses UTC, reduced motion and a 1×
pixel ratio. Avoid editing or rebuilding the app during a development run,
as hot reload can reset the page.

These are settled browser views. They cover the named catalog, with no claim
about every possible document, native dialog or transition. The native desktop
app lives in `desktop/`; for timing problems in the legacy Electron shell, use
the [desktop recorder](../scripts/electron-run/runCli.ts) and
`pnpm electron:run recording review <path> --step 0.25` to extract frames.

A hidden Electron window paints only when its page changes, so a CDP
screenshot of a settled hidden window can wait for a frame that never comes.
On Windows 11 `Page.captureScreenshot` hung that way after a page jump. A
script that captures a hidden window over CDP keeps a frame stream open
around the capture with
[`startRendererFrameStream`](../scripts/diagnostics/startRendererFrameStream.ts),
as the desktop recorder and `pnpm diag:desktop-baseline` do, and bounds the
capture with a timeout.
