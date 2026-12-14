# Document, page and annotation lessons

These are computer browser guides. Use the English web viewer in an isolated
Playwright Chromium session, not Electron, a compact layout or a personal profile.
The video is silent. The player aligns each detail and localized instruction
with its source frame using the shared lesson manifest.

## Reproduce

From the repository root, use the workspace dependencies, Playwright Chromium,
Poppler and the shared guide renderer toolchain. Set `VIEWER_ORIGIN` to inspect
a specific build (default: the public viewer). A single lesson does not need
the other lessons’ captures.

```sh
set -e
dir=landing/recorder/documents-howto
slug=export-pages
node "$dir/capture.mjs" "$slug"
node "$dir/stories.mjs" "$slug"
node landing/recorder/guides/render.mjs ".devkit/films/$slug/story.json"
```

Use the same commands for `combine-pdfs`, `organize-pages`, `insert-pages`,
`number-pages`, `annotate-pdf`, `add-text-arrow`, `print-pages`, and
`insert-image`. Only `insert-image` needs this **prior** step to prepare the
picture that the user places on the PDF. Set `STUDIO` to the cpp-renderer
skill directory. The inserted picture is synthetic, not a signature.

```sh
out=.devkit/extract-pages
node landing/recorder/extract-pages/atlas.mjs
pdftoppm -scale-to 600 "$out/Atlas.pdf" "$out/page"
uv run --script "$STUDIO/scripts/render.py" landing/recorder/extract-pages/sheet.cpp \
  -o "$out/art2" --size 640x450 --grid 3 --jobs 3 --seed 42 --set page=2 --set tilt=.06
```

## Verify

The script records the entire 1056 × 762 CSS pixel viewport at 4× density (4224 × 3048 pixels).
It captures intermediate states during real drags and allows toolbar tooltips
to appear. Coordinates in the story are CSS pixels; focus is an action target,
and detail is a simultaneous magnification, never a replacement for the workspace.
Inspect both at narrow width after any viewer layout change.

- Use only the generated Atlas fixtures. The browser uses its download fallback
  instead of opening OS pickers. Check the unchanged input hashes in the log.
- Saved PDFs are parsed and opened in a fresh session. Check order, orientation,
  labels or marks against the reopened result. The image export ends with the
  actual JPEG reopened in the browser. No native dialogs are simulated.
- The print test replaces the browser print handoff before the viewer loads,
  including child frames. It checks that the prepared sheet contains Atlas 2
  on the left and 3 on the right, then displays the browser-composed sheet
  itself. It never sends a physical print job.
