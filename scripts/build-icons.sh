#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."

for tool in rsvg-convert magick iconutil; do
  command -v "$tool" >/dev/null || { echo "Missing icon build tool: $tool" >&2; exit 1; }
done

tmp="$(mktemp -d "${TMPDIR:-/tmp}/evb-icons.XXXXXX")"
trap 'rm -rf "$tmp"' EXIT
mkdir "$tmp/icon.iconset"

# Rasterize the compact artwork explicitly. librsvg does not apply viewport media queries.
render() {
  local svg="$1" name="$2"
  rsvg-convert -w 1024 "$svg" -o "$tmp/$name.png"
  sed -e 's/\.small { display: none }/.full { display: none }/' \
      -e 's/48.4 31/47 31/;s/51.6 31/53 31/' "$svg" |
    rsvg-convert -w 128 -o "$tmp/$name-small.png"
}

# Fit the mark inside each platform's safe area.
tile() {
  local name="$1" size="$2" canvas="$3" output="$4"
  if (( size <= 20 )); then name="$name-small"; fi
  magick "$tmp/$name.png" -resize "${size}x${size}" -background none -gravity center \
    -extent "$canvas" -depth 8 -strip "PNG32:$output"
}

desktop_icons() {
  local name="$1" out="$2"
  tile "$name" 432 512x512 "$out/icon.png"
  for size in 16 20 24 32 40 48 64 128 256; do
    tile "$name" "$(( (size * 27 + 16) / 32 ))" "${size}x${size}" "$tmp/win-$size.png"
  done
  magick "$tmp/win-"{16,20,24,32,40,48,64,128,256}.png "$out/icon.ico"

  # The macOS grid fits an 824 px mark on a 1024 px canvas.
  tile "$name" 824 1024x1024 "$tmp/mac-base.png"
  magick "$tmp/mac-base.png" \( +clone -background black -shadow 30x8+0+6 \) \
    +swap -background none -layers merge +repage -gravity center -extent 1024x1024 "$tmp/mac.png"
  tile "$name-small" 103 128x128 "$tmp/mac-small.png"
  for size in 16 32 128 256 512; do
    tile mac "$size" "${size}x${size}" "$tmp/icon.iconset/icon_${size}x${size}.png"
    tile mac "$((size * 2))" "$((size * 2))x$((size * 2))" "$tmp/icon.iconset/icon_${size}x${size}@2x.png"
  done
  iconutil -c icns "$tmp/icon.iconset" -o "$out/icon.icns"
}

if [[ "$#" == 1 && "$1" == --next ]]; then
  out=desktop/assets/next
  sed -e 's/#526981/#FFAA27/;s/#354960/#FF711E/;s/#1c2b40/#F13935/' \
      -e 's/#9eafbf/#748397/g' resources/icon.svg >"$out/icon.svg"
  render "$out/icon.svg" next
  desktop_icons next "$out"
  node desktop/scripts/repack-icons.mjs "$out/icon.png" "$out/icon.icns"
  exit 0
elif [[ "$#" != 0 ]]; then
  echo "Usage: $0 [--next]" >&2
  exit 2
fi

cp resources/icon.svg public/favicon.svg
sed -e 's/#526981/#fbbf24/;s/#354960/#d97706/;s/#1c2b40/#92400e/' resources/icon.svg >public/favicon-dev.svg
for name in favicon favicon-dev; do
  render "public/$name.svg" "$name"
  for size in 16 32 48; do
    tile "$name" "$size" "${size}x${size}" "$tmp/$name-$size.png"
  done
  cp "$tmp/$name-16.png" "public/$name-16x16.png"
  cp "$tmp/$name-32.png" "public/$name-32x32.png"
  magick "$tmp/$name-"{16,32,48}.png "public/$name.ico"
done
for size in 192 512; do
  tile favicon "$size" "${size}x${size}" "public/app-icon-$size.png"
done
# iOS provides the corner mask.
sed 's/rx="23"/rx="0"/' resources/icon.svg | rsvg-convert -w 180 -o public/apple-touch-icon.png
cp public/{apple-touch-icon.png,favicon.svg,favicon.ico,favicon-16x16.png,favicon-32x32.png,app-icon-192.png,app-icon-512.png} landing/public/

desktop_icons favicon resources
for size in 16 32 48 128; do
  cp "$tmp/win-$size.png" "packages/chrome-extension/icons/icon-$size.png"
done

# Preserve the Windows Store tile dimensions and wide tile padding.
tile favicon 262 310x310 build/appx/LargeTile.png
tile favicon 60 71x71 build/appx/SmallTile.png
tile favicon 126 620x300 build/appx/SplashScreen.png
tile favicon 126 150x150 build/appx/Square150x150Logo.png
tile favicon 37 44x44 build/appx/Square44x44Logo.png
tile favicon 42 50x50 build/appx/StoreLogo.png
tile favicon 93 310x150 build/appx/Wide310x150Logo.png
