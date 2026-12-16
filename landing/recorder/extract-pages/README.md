# Extract pages, computer and phone browser

Run from the repository root with the workspace dependencies, Chrome, FFmpeg,
Poppler and the shared guide renderer’s prerequisites. Set VIEWER_ORIGIN for
a local viewer or CHROME_CHANNEL for another installed Chromium channel.
Render the [sample PDF artwork](../guides/README.md#mobile-sample-pdfs) before recording the phone variant.

```sh
set -e
for view in computer phone; do
  for lang in en ru; do
    node landing/recorder/extract-pages/capture.mjs "$view" "$lang"
    node landing/recorder/guides/render.mjs ".devkit/tutorials/extract-pages/$view/$lang/story.json"
  done
done
```

Each take starts in a fresh browser profile with the sidebar closed. Browser
file handles are disabled to exercise the download fallback. A synthetic Atlas
PDF is generated locally. The full 1056 × 762 computer and 390 × 844 phone
viewports are captured at 4× pixel density. Real checked thumbnails, intervening
wheel or touch frames, the selection count, the Extract button and tooltip, and
the resulting tab are captured at the native viewport aspect ratio. Each run
checks the downloaded PDF contains 2, 3, 5 in that order and the source still
contains 1 through 6. The compact take opens More tools → Pages and bookmarks before each selection or review. It uses browser touch emulation, not a native
Android app recording.

Review the actual served player at small and large widths. Check the cue,
same-frame enlarged detail and cursor or contact as the selection scrolls.
Check that the selection bar does not hide any page number. At 14 seconds on
computer, both the Select page tooltip and the label below page 3 must be readable.
At about 23 seconds on computer or phone, verify the focus is on the
page with the down arrow, not the neighboring image export. The next step
shows the copy’s thumbnails and the computer film returns to the original.
The four takes share localized written guides with stable per-layout steps.
