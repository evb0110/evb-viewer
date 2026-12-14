# Page and annotation guides

These films show actual EVB browser controls using the synthetic Atlas document.
The left pane is cut from the browser at each action. The right pane illustrates
the paper order with the same C++-rendered sheets as the extraction guide.
A common silent film per lesson has translated prompts in WebVTT. The native
controls and captions occupy the lower quarter. No rendering happens at runtime.

From the repo root, use workspace dependencies, Playwright Chromium, FFmpeg
with libx264, Poppler, uv, and the C++17 cpp-renderer studio. Set STUDIO to
the studio directory. To capture a particular build, set VIEWER_ORIGIN to
that viewer instead of the public web app.

```sh
set -e
dir=landing/recorder/documents-howto
out=.devkit/extract-pages
for lesson in combine-pdfs organize-pages insert-pages number-pages annotate-pdf export-pages add-text-arrow print-pages; do
  node "$dir/capture.mjs" "$lesson"
done
pdftoppm -scale-to 600 "$out/Atlas.pdf" "$out/page"
for n in 1 2 3 4; do
  uv run --script "$STUDIO/scripts/render.py" landing/recorder/extract-pages/sheet.cpp \
    -o "$out/art$n" --size 640x450 --grid 3 --jobs 3 --seed 42 --set "page=$n" --set tilt=.06
done
# The image guide inserts the second sheet produced above.
node "$dir/capture.mjs" insert-image
uv run --script "$dir/film.py"
```

Run capture with the additional argument `touch` for optional compact input
checks of combine-pdfs and export-pages. They do not overwrite desktop takes.
The browser uses its download fallback instead of OS pickers. The scripts
check the resulting page sequence, orientation, annotation objects, label
prefix or image type. The arrow and image captures also reopen the saved
PDFs in a fresh browser profile and check the Annotations list. Verify the edited film visually: UI crops assume a
1120 × 900 CSS pixel viewport and English desktop controls. For text changes
alone, pass `--text` to film.py with the working capture folder available.

The print example uses a disposable headless web session. Before loading
the viewer it replaces the native print handoff in every frame. It records
the actual single sheet that EVB composes from pages 2–3, not a system
dialog or a physical print job. Check the sheet for 2 on the left, 3 on
the right, and no cover. To render only this guide after preparing the
sheets above, run `uv run --script "$dir/film.py" print-pages`.
