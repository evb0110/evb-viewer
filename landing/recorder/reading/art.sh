set -e
out=".devkit/reading"
mkdir -p "$out/render/.devkit/extract-pages"
pdftoppm -r 72 -l 4 "$out/Coast.pdf" "$out/render/.devkit/extract-pages/page"
src="$PWD/landing/recorder/extract-pages/sheet.cpp"
cd "$out/render"
for n in 1 2 3 4; do uv run --script "$HOME/.agents/skills/cpp-renderer/scripts/render.py" "$src" -o "../art$n" --size 672x474 --grid 4 --jobs 3 --set page=$n --set tilt=.04 --seed 42; done
