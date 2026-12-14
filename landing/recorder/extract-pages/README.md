# Extract pages tutorial

The silent 22-second film uses actual browser frames, not a simulated sidebar.
A headless Chromium session opens a synthetic six-page Atlas PDF, selects
2, 3 and 5 by their checkboxes, extracts and checks the resulting file with
Poppler. It exercises the browser's download path (no native file pickers).
The selection stack is made from those same pages, projected onto curled
surfaces in the external C++17 `cpp-renderer` studio. No user files are used.
Only the MP4, poster and timed text are served; no renderer runs on the site.

Run from the repository root with workspace dependencies, Playwright Chromium,
Poppler, FFmpeg (libx264), uv and cpp-renderer installed. Set `STUDIO` to the
skill directory and `FILM_FONT` to an Arial Bold-compatible font with Cyrillic
support when not on macOS. Set `VIEWER_ORIGIN` to test a local build instead of
the public web viewer. Captures depend on the app revision, fonts and browser.

```sh
set -e
dir=landing/recorder/extract-pages
out=.devkit/extract-pages
for lang in en ru fr de es it pt pt-BR nl; do
  node "$dir/capture.mjs" "$lang"
done
node "$dir/capture.mjs" ru touch  # optional compact-layout check
pdftoppm -scale-to 600 "$out/Atlas.pdf" "$out/page"
for page in 1 2 3 5; do
  uv run --script "$STUDIO/scripts/render.py" "$dir/sheet.cpp" \
    -o "$out/art$page" --size 880x620 --grid 4 --jobs 4 --seed 42 \
    --set "page=$page" --set tilt=.05
done
uv run --script "$dir/film.py"
```

Pass locale codes to film.py to encode a subset. Review the actual frames
before committing: the click positions come from measured controls but the
camera crops and timing are tuned for this fixture and viewport. Pay special
attention to the revealed checkbox, the Extract tooltip, and the new tab.
