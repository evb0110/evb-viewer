# TIFF, DjVu, PDF repair and region capture

From the repository root, install workspace dependencies, Playwright Chromium,
Poppler, DjVuLibre, ImageMagick, qpdf, FFmpeg, uv and the shared guide renderer
prerequisites. Use the generated Atlas fixtures, never personal files.
VIEWER_ORIGIN can select a local build instead of the public web viewer.

## Browser on a computer

    sh landing/recorder/conversions/prepare.sh
    node landing/recorder/conversions/capture.mjs
    uv run --script landing/recorder/conversions/film.py images djvu repair
    node landing/recorder/guides/render.mjs .devkit/conversions/{images-to-pdf,djvu-to-pdf,repair-pdf}.json

Each workflow uses a fresh English browser context (1320 × 900 CSS pixels, 4×) without
OS file pickers. The recorder inspects the download and opens it in a second
fresh context. It checks both pages of the TIFF before the PNG, both pages
of a converted DjVu, and all six pages of a repaired PDF against the original
artwork via Poppler. For the last case, the script damages only the cross-
reference offset on a disposable copy. qpdf must warn about the input, find no
errors in the saved file and the extracted text must keep the same page order.
This demonstrates one recoverable fault, not restoration of missing content.

## Mac app

Run the preparation above first. Set VIEWER_EXECUTABLE to the installed macOS
binary inside the app bundle. Use a Retina display.

    pnpm exec tsx scripts/release/capturePackagedRegionTutorial.ts
    uv run --script landing/recorder/conversions/film.py native
    node landing/recorder/guides/render.mjs .devkit/conversions/copy-region.json

An isolated hidden copy opens the synthetic PDF.
The recorder keeps the toolbar, document and confirmation in view. Only the
status bar containing the local path is excluded. Electron paints each 900 × 635
CSS pixel shot at 4×. Because a display density change invalidates a pending
selection, the recorder repeats the same drag at the physical 2× Retina
density for the actual copy, then records the confirmation at 4×.
The PNG passed to the clipboard API is checked against the selected area
without writing to the system clipboard. The film ends at the app’s Copied
confirmation, not a paste into another app.

Review the full picture and each linked detail together after encoding.
Step IDs in landing/app/tutorials must match the generated chapter manifest.
Localized instructions are rendered by the player, not painted into the video.
