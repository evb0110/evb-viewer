#!/bin/sh

set -eu

mode=${1:-}
output_root=${2:-.devkit/scratch/scan-cleanup-oracles}

run_catastrophe_oracle() {
  cargo run --manifest-path native/Cargo.toml --locked --profile oracle \
    --package evb-scan-cleanup --bin scan-cleanup-harness -- \
    --baseline native/scan-cleanup/harness-baseline.json \
    --out "$output_root/native"
}

prepare_export_oracles() {
  node scripts/ensure-wasm-artifacts.mjs
  if [ ! -f dist-electron/scan-cleanup-engine-worker.js ]; then
    pnpm run build:electron
  fi
  export TSX_TSCONFIG_PATH=tsconfig.scripts.json
}

run_stroke_weight_oracle() {
  stroke_output="$output_root/stroke-weight"
  mkdir -p "$stroke_output"
  node --test scripts/diagnostics/stroke-weight-oracle/stroke-weight-oracle.test.mjs
  node --import tsx scripts/diagnostics/run-scan-cleanup-stroke-calibration.ts "$stroke_output"
  stroke_render_dpi=$(node --input-type=module -e '
    import { readFileSync } from "node:fs";
    import { join } from "node:path";
    const paths = [
      "diyarbakir-clean.json",
      "wahrscheinlich-clean.json",
      "handschrift-clean.json",
    ];
    const dpis = paths.map((p) => JSON.parse(readFileSync(join(process.argv[1], p), "utf8")).renderDpi);
    const first = dpis[0];
    if (!Number.isFinite(first) || dpis.some((d) => Math.abs(d - first) > 1e-6)) {
      throw new Error(`inconsistent stroke-weight renderDpi values: ${JSON.stringify(dpis)}`);
    }
    process.stdout.write(String(first));
  ' "$stroke_output")
  oracle_python="${EVB_PYTHON:-$HOME/.cache/evb-viewer/venv/bin/python3}"
  [ -x "$oracle_python" ] || oracle_python=python3
  "$oracle_python" scripts/diagnostics/stroke-weight-oracle/stroke_weight_oracle.py \
    --image "$stroke_output/diyarbakir-clean.png" \
    --image "$stroke_output/wahrscheinlich-clean.png" \
    --image "$stroke_output/handschrift-clean.png" \
    --dpi "$stroke_render_dpi" \
    --out "$stroke_output/report.json"
  node scripts/diagnostics/stroke-weight-oracle/assert-calibration.mjs \
    --report "$stroke_output/report.json" \
    --reference scripts/diagnostics/stroke-weight-oracle/calibration/s5-line-stroke-budget-green.json
}

supports_type_stripping() {
  command -v node >/dev/null 2>&1 || return 1
  node -e '
    const [major, minor] = process.versions.node.split(".").map(Number);
    process.exit(major > 22 || (major === 22 && minor >= 18) ? 0 : 1);
  '
}

run_export_oracles() {
  rgb_output="$output_root/rgb-camera"
  mkdir -p "$rgb_output"
  node scripts/diagnostics/generate-scan-cleanup-rgb-fixture.mjs \
    --out "$rgb_output/source.pdf"

  node scripts/diagnostics/scan-cleanup-preview-harness.mjs \
    --source tests/fixtures/electron/test-scanned.pdf \
    --pages 1 \
    --out "$output_root/preview" \
    --check

  node scripts/diagnostics/scan-cleanup-word-loss-audit.mjs \
    --source tests/fixtures/electron/test-scanned.pdf \
    --cleaned "$output_root/preview/final-reference.pdf" \
    --mapping "$output_root/preview/final-reference.pdf.summary.json" \
    --from 1 \
    --to 1 \
    --out "$output_root/word-loss.json" \
    --fail-on any

  node scripts/diagnostics/scan-cleanup-preview-harness.mjs \
    --source "$rgb_output/source.pdf" \
    --pages 1 \
    --out "$rgb_output/preview" \
    --check

  node scripts/diagnostics/scan-cleanup-word-loss-audit.mjs \
    --source "$rgb_output/source.pdf" \
    --cleaned "$rgb_output/preview/final-reference.pdf" \
    --mapping "$rgb_output/preview/final-reference.pdf.summary.json" \
    --from 1 \
    --to 1 \
    --out "$rgb_output/word-loss.json" \
    --fail-on any

  release_output="$output_root/release-grayscale"
  mkdir -p "$release_output"
  node scripts/diagnostics/scan-cleanup-preview-harness.mjs \
    --source tests/fixtures/release/scan-cleanup-four-page-grayscale.pdf \
    --pages 1-4 \
    --out "$release_output/preview" \
    --check
}

run_affected_oracles() {
  remote_name=$1
  upstream_ref=$(git rev-parse --abbrev-ref --symbolic-full-name '@{upstream}' 2>/dev/null || true)
  if [ -z "$upstream_ref" ]; then
    upstream_ref="$remote_name/main"
  fi
  scan_cleanup_changed=1
  native_changed=1
  if ! git rev-parse --verify "$upstream_ref^{commit}" >/dev/null 2>&1; then
    printf '%s\n' "warning: cannot resolve upstream ref $upstream_ref; running all scan-cleanup oracles conservatively" >&2
    scan_cleanup_changed=1
    native_changed=1
  else
    if classifier_json=$(node scripts/ci/classify-changed-areas.mjs \
      --base="$upstream_ref" --head=HEAD --include-worktree); then
      if selected_flags=$(printf '%s' "$classifier_json" | node --input-type=module -e '
        import { readFileSync } from "node:fs";
        const payload = JSON.parse(readFileSync(0, "utf8"));
        if (!Array.isArray(payload.selected)) process.exit(1);
        const selected = new Set(payload.selected);
        process.stdout.write(`${selected.has("scan_cleanup_oracles") ? 1 : 0} ${selected.has("rust") ? 1 : 0}\n`);
      '); then
        read -r scan_cleanup_changed native_changed <<EOF
$selected_flags
EOF
      else
        printf '%s\n' 'warning: expected changed-area outputs missing; running all scan-cleanup oracles conservatively' >&2
        scan_cleanup_changed=1
        native_changed=1
      fi
    else
      printf '%s\n' 'warning: changed-area classification failed; running all scan-cleanup oracles conservatively' >&2
      scan_cleanup_changed=1
      native_changed=1
    fi
  fi

  if [ "$scan_cleanup_changed" -eq 0 ] && [ "$native_changed" -eq 0 ]; then
    printf '%s\n' "No scan-cleanup oracle inputs changed relative to $upstream_ref; skipping."
    return
  fi

  if [ "$scan_cleanup_changed" -eq 1 ] && ! supports_type_stripping; then
    printf '%s\n' 'scan-cleanup affected oracles require Node >= 22.18 for TypeScript stripping.' >&2
    exit 1
  fi
  if [ "$native_changed" -eq 1 ]; then
    run_catastrophe_oracle
  fi
  if [ "$scan_cleanup_changed" -eq 0 ]; then
    printf '%s\n' "No scan-cleanup export oracle inputs changed relative to $upstream_ref; native catastrophe oracle complete."
    return
  fi
  prepare_export_oracles
  run_stroke_weight_oracle
  run_export_oracles
}

case "$mode" in
  native)
    run_catastrophe_oracle
    ;;
  export)
    if ! supports_type_stripping; then
      printf '%s\n' 'scan-cleanup export oracles require Node >= 22.18 for TypeScript stripping.' >&2
      exit 1
    fi
    prepare_export_oracles
    run_stroke_weight_oracle
    run_export_oracles
    ;;
  affected)
    remote_name=${3:-origin}
    run_affected_oracles "$remote_name"
    ;;
  *)
    printf '%s\n' 'usage: scripts/ci/scan-cleanup-oracles.sh <native|export|affected> [output-root] [remote]' >&2
    exit 2
    ;;
esac
