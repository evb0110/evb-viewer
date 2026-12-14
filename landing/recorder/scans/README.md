# Scan lessons

The source is the four-page public-domain Nöldeke scan from the landing film. All commands run from the repository root. The default is the released web app; set VIEWER_ORIGIN to use a staging build. The scripts create temporary browser contexts with the native file pickers disabled to exercise browser downloads. They use no customer documents or credentials.

## Scan cleanup

Use workspace dependencies, Google Chrome, Poppler, ImageMagick and the shared guides renderer.

```sh
node landing/recorder/scans/cleanup.mjs computer-en computer-ru phone-en phone-ru wide-en wide-ru
node landing/recorder/scans/cleanup-story.mjs computer-en computer-ru phone-en phone-ru
node landing/recorder/guides/render.mjs .devkit/scans-v2/clean-scans/{computer-en,computer-ru,phone-en,phone-ru}/story.json
```

The computer and phone films come from separate browser sessions at 1056 × 762 and 360 × 640 CSS pixels (2× captures). Phone uses Chrome touch emulation, not native Android. The swipe frames record touch events in the actual menu. The wide variants show just the optional direct toolbar shortcut as a still alongside the instructions; they are never spliced into a film.

Review the captures under .devkit/scans-v2/clean-scans in each language. Waits are condensed. Check that the preview has loaded, page counts have settled and the result message is visible. The script checks that the new copy has four pages and a different name and hash, verifies the source hash hasn't changed and reopens each PDF in a fresh browser context. Compare input/first.png and input/last.png against their result counterparts for missing edge text before approving a new render.

## OCR, DOCX and crop

Only the English interface is filmed; step headings supply localized WebVTT captions. The C++ studio scene draws a stack of curled pages with a moving brass loupe. The page, dialogs, and results to its right are captures of the real application, not a UI mock. Waits have been shortened.

Run from the repository root with the workspace dependencies, Playwright Chromium, Poppler, unzip, FFmpeg with libx264, uv, and cpp-renderer installed:

```sh
# By default, exercise the released web app. Set VIEWER_ORIGIN to test a staging build.
node landing/recorder/scans/capture.mjs ocr crop
for i in 1 2 3 4; do
    uv run --script ~/.agents/skills/cpp-renderer/scripts/render.py \
        landing/recorder/scans/folio.cpp -o .devkit/scans/folio$i \
        --size 480x580 --grid 3 --jobs 4 --set step=$i
done
uv run --script landing/recorder/scans/film.py
```

Pass the desired slug(s) to film.py for a partial build. The ocr session supplies both searchable-pdf and review-to-docx. It starts with a fresh browser profile and needs network access for the German model. Text recognition can change; the script stops if the demonstration typo or the corrected DOCX text no longer matches. Recheck framing, lesson copy and pointer positions against the resulting images before publishing any new capture.

Check the downloaded files in .devkit/scans:

- result.pdf: search for Edessa and check the text layer with pdftotext. The recording includes two hits on page 1.
- result.docx: the exported current page contains “einen, jacobitische” in word/document.xml. The draft edit here is not a PDF correction.
- cropped.pdf: run `pdfinfo -f 1 -l 2 -box .devkit/scans/cropped.pdf`. Only page 1 should have a smaller CropBox than MediaBox.

The compact recordings use 390 × 844 Chromium touch emulation, not a native Android build. Native file pickers are disabled for the captures to verify the browser download fallback. No user documents or signing credentials are needed.
