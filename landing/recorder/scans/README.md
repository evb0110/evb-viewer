# Scan lessons

The same four-page public-domain Nöldeke scan used in the landing film drives all four lessons. Only the English interface is filmed; step headings supply localized WebVTT captions. The C++ studio scene draws a stack of curled pages with a moving brass loupe. The page, dialogs, and results to its right are captures of the real application, not a UI mock. Waits have been shortened.

Run from the repository root with the workspace dependencies, Playwright Chromium, Poppler, unzip, FFmpeg with libx264, uv, and cpp-renderer installed:

```sh
# By default, exercise the released web app. Set VIEWER_ORIGIN to test a staging build.
node landing/recorder/scans/capture.mjs ocr compact crop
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
- cleaned.pdf: compare the four pages with the original, including the outer text lines.
- cropped.pdf: run `pdfinfo -f 1 -l 2 -box .devkit/scans/cropped.pdf`. Only page 1 should have a smaller CropBox than MediaBox.

The compact recordings use 390 × 844 Chromium touch emulation, not a native Android build. Native file pickers are disabled for the captures to verify the browser download fallback. No user documents or signing credentials are needed.
