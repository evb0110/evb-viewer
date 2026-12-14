# Make a PDF smaller

Run from the repository root with workspace dependencies, Playwright Chromium,
Poppler, Python 3, FFmpeg, ImageMagick and the shared guide renderer prerequisites:

    node landing/recorder/optimize-pdf/capture.mjs
    python3 landing/recorder/optimize-pdf/film.py
    node landing/recorder/guides/render.mjs .devkit/optimize-pdf/optimize-pdf.json

A fresh desktop browser opens the project's public-domain four-page Nöldeke
scan in the public web app (or VIEWER_ORIGIN). With the native file picker
unavailable, Save Copy triggers a download. The script compares byte counts,
checks page counts with pdfinfo and reopens the download. Smaller size is
a check for this fixture, not a promise for arbitrary input.

The full 1152 × 860 CSS pixel desktop window stays visible at 4× capture density. Check the live detail
against the actual size labels, the same line of fine print in both 100%
previews and the saved-copy confirmation. Match localized written steps to
the generated manifest, not separate timed text tracks.
