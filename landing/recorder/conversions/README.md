# TIFF, DjVu and damaged PDF guides

The English desktop recordings are real actions on synthetic Atlas files.
The translated five-step instructions in landing/app/tutorials also serve as
the timed captions. The right-hand paper models are the same source pages
projected onto the extraction lesson’s C++ surfaces. Only MP4, WebP and WebVTT
are delivered to the browser.

From the repo root, install workspace dependencies, Playwright Chromium,
Poppler, DjVuLibre, ImageMagick, qpdf, FFmpeg (libx264), uv and cpp-renderer.
STUDIO may specify the skill directory. VIEWER_ORIGIN selects the web viewer
to capture, defaulting to the current public app. The app is opened with OS
file pickers unavailable, so this verifies the browser download path.

    sh landing/recorder/conversions/prepare.sh
    node landing/recorder/conversions/capture.mjs
    uv run --script landing/recorder/conversions/film.py

Use only generated fixtures. The first demonstration combines both frames
of a two-page TIFF with a PNG. The second converts a two-page DjVu before
using Save As. The third opens a disposable copy with startxref pointing
into the PDF header. The viewer can recover this type of damage on open;
the repair command saves the recovered document. This is not a recovery
method for missing pages. No personal documents are used.

The capture script checks qpdf diagnostics, PDF page counts and repaired
text order, then reopens each result. Rendering compares every output page
against the corresponding source via Poppler. Check the final encoded frames
at all five captions: the crops are calibrated to 1320 × 900, zoom 100%,
device scale 1.5. The bottom quarter is reserved for captions and controls.
