#!/bin/sh
set -eu
out=.devkit/optimize-pdf
pdftoppm -singlefile -scale-to 980 landing/recorder/documents/noldeke-1880-raw-scan.pdf "$out/original"
pdftoppm -singlefile -scale-to 980 "$out/result.pdf" "$out/copy"
for n in original copy; do
  uv run --script "$HOME/.agents/skills/cpp-renderer/scripts/render.py" landing/recorder/optimize-pdf/sheet.cpp \
    -o "$out/$n" --size 600x800 --grid 3 --jobs 3 --seed 42 --set copy=$([ "$n" = "original" ] && echo 0 || echo 1)
done
