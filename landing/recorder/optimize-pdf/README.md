# Smaller PDF demonstration

Uses the public-domain Nöldeke scan already in the project. Run from the repository root, with Playwright Chromium, Poppler, the cpp-renderer skill, uv and FFmpeg installed:

```sh
node landing/recorder/optimize-pdf/capture.mjs
sh landing/recorder/optimize-pdf/art.sh
uv run --script landing/recorder/optimize-pdf/film.py
node landing/recorder/optimize-pdf/capture.mjs touch
```

The desktop recording and compact check use the production browser viewer unless VIEWER_ORIGIN is set. Disabling the optional file picker API selects the browser download path. Both runs check the output is smaller and still has all four pages. The rendered paper at the right uses the first page of the original PDF before compression and the saved result afterwards. Check the crop proof in .devkit/optimize-pdf/proof.jpg when the UI changes. Keep the nine WebVTT tracks in step with the seven shots.
