#!/bin/sh
set -eu
out=.devkit/conversions
sheets=.devkit/extract-pages
mkdir -p "$out"
node "${ATLAS:-landing/recorder/extract-pages/atlas.mjs}"
pdftoppm -r 72 "$sheets/Atlas.pdf" "$sheets/page"
for n in 1 2; do
 c44 -dpi 100 "$sheets/page-$n.ppm" "$out/$n.djvu"
done
djvm -c "$out/Coast.djvu" "$out/1.djvu" "$out/2.djvu"
magick "$sheets/page-1.ppm" "$sheets/page-2.ppm" -depth 8 -compress LZW "$out/Coast.tif"
magick "$sheets/page-3.ppm" "$out/Ridge.png"
for n in 1 2 3 6; do
 uv run --script "${STUDIO:-$HOME/.agents/skills/cpp-renderer}/scripts/render.py" landing/recorder/extract-pages/sheet.cpp \
   -o "$out/art$n" --size 560x400 --grid 3 --jobs 2 --seed 42 --set "page=$n" --set tilt=.04
done
