#!/bin/bash
set -euo pipefail

project_root="$(cd "$(dirname "$0")/.." && pwd)"
case "$(uname -m)" in
  arm64) platform_arch="darwin-arm64" ;;
  x86_64) platform_arch="darwin-x64" ;;
  *) echo "Unsupported macOS print-helper architecture: $(uname -m)" >&2; exit 1 ;;
esac

output_dir="$project_root/.tmp/pdf-print-dialog/$platform_arch/bin"
mkdir -p "$output_dir"
minimum_system_version="$(awk '/^  minimumSystemVersion:/ {gsub(/"/, "", $2); print $2}' "$project_root/electron-builder.yml")"
[ -n "$minimum_system_version" ] || { echo "Missing macOS minimumSystemVersion" >&2; exit 1; }
tmp_output="$output_dir/pdf-print-dialog.$$.tmp"
trap 'rm -f "$tmp_output"' EXIT
xcrun swiftc \
  -target "$(uname -m)-apple-macosx$minimum_system_version" \
  -O \
  -framework AppKit \
  -framework PDFKit \
  "$project_root/native/macos-pdf-print-dialog/main.swift" \
  -o "$tmp_output"
chmod 755 "$tmp_output"
"$tmp_output" --version >/dev/null
mv -f "$tmp_output" "$output_dir/pdf-print-dialog"
