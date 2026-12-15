#!/usr/bin/env bash
# Builds the OCR engine pairs: the desktop's pinned Tesseract and Leptonica,
# compiled to WebAssembly as the stock command-line program with packed SIMD128
# batched LSTM kernels, fast PNM I/O, and O(block-rows) iterator traversal:
#   1. evb-tesseract.{wasm,mjs}: pure SIMD128, single-threaded (universal browser + desktop fallback).
#   2. evb-tesseract-threads.{wasm,mjs}: SIMD128 + Relaxed SIMD + pthreads, with
#      bulk memory instructions lowered for V8 shared-memory growth safety (desktop V8).
#
# Output: $OUT_DIR/evb-tesseract.{mjs,wasm} and $OUT_DIR/evb-tesseract-threads.{mjs,wasm}.
# Needs an activated emsdk at EMSCRIPTEN_VERSION (source emsdk_env.sh first) and node.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
PROJECT_ROOT="$(dirname "$SCRIPT_DIR")"
# shellcheck source=scripts/tesseract-source-pins.sh
. "$SCRIPT_DIR/tesseract-source-pins.sh"
EMSCRIPTEN_VERSION="6.0.12"
OUT_DIR="${OUT_DIR:-$PROJECT_ROOT/.devkit/tmp/tesseract-wasm}"
TMP_ROOT="${TMPDIR:-$PROJECT_ROOT/.devkit/tmp}"
mkdir -p "$TMP_ROOT"
BUILD_DIR="$(mktemp -d "$TMP_ROOT/tesseract-wasm-XXXXXX")"
trap 'rm -rf -- "$BUILD_DIR"' EXIT

actual_version="$(emcc -dumpversion)"
if [ "$actual_version" != "$EMSCRIPTEN_VERSION" ]; then
  echo "Error: Emscripten $EMSCRIPTEN_VERSION is required, found $actual_version" >&2
  exit 2
fi
embuilder build zlib

curl -fsSL -o "$BUILD_DIR/tesseract.tar.gz" \
  "https://github.com/tesseract-ocr/tesseract/archive/refs/tags/$TESSERACT_VERSION.tar.gz"
curl -fsSL -o "$BUILD_DIR/leptonica.tar.gz" \
  "https://github.com/DanBloomberg/leptonica/archive/refs/tags/$LEPTONICA_VERSION.tar.gz"
echo "$TESSERACT_SHA256  $BUILD_DIR/tesseract.tar.gz" | shasum -a 256 -c -
echo "$LEPTONICA_SHA256  $BUILD_DIR/leptonica.tar.gz" | shasum -a 256 -c -
tar -xzf "$BUILD_DIR/tesseract.tar.gz" -C "$BUILD_DIR"
tar -xzf "$BUILD_DIR/leptonica.tar.gz" -C "$BUILD_DIR"

# Bulk row PNM reader (eliminates byte-by-byte fread on 300 DPI P5/P6 inputs).
patch -p0 -d "$BUILD_DIR/leptonica-$LEPTONICA_VERSION" \
  < "$SCRIPT_DIR/patches/leptonica-$LEPTONICA_VERSION-fast-pnm-read.patch"

# WebAssembly has no cpuid; SIMD128 provides Tesseract's SSE4.1 dot product.
patch -p0 -d "$BUILD_DIR/tesseract-$TESSERACT_VERSION" \
  < "$SCRIPT_DIR/patches/tesseract-$TESSERACT_VERSION-simddetect-emscripten.patch"
patch -p0 -d "$BUILD_DIR/tesseract-$TESSERACT_VERSION" \
  < "$SCRIPT_DIR/patches/tesseract-$TESSERACT_VERSION-reuse-wasm-engine.patch"
patch -p0 -d "$BUILD_DIR/tesseract-$TESSERACT_VERSION" \
  < "$SCRIPT_DIR/patches/tesseract-$TESSERACT_VERSION-float32-weights.patch"
patch -p0 -d "$BUILD_DIR/tesseract-$TESSERACT_VERSION" \
  < "$SCRIPT_DIR/patches/tesseract-$TESSERACT_VERSION-fast-lstm.patch"

# Deterministic paths in the binaries, whatever the temporary directory is.
prefix_map="-ffile-prefix-map=$BUILD_DIR=/build"

build_variant() {
  local variant="$1"
  local out_base="$2"
  local c_flags="$3"
  local cxx_flags="$4"
  shift 4
  local extra_link_flags=("$@")

  local lep_build="$BUILD_DIR/leptonica-build-$variant"
  local lep_install="$BUILD_DIR/leptonica-install-$variant"
  local tess_build="$BUILD_DIR/tesseract-build-$variant"

  # Leptonica needs zlib for Tesseract's PDF renderer; without it the text-only
  # PDF content stream is garbage. Pages arrive as PNM, so no image codecs.
  emcmake cmake -S "$BUILD_DIR/leptonica-$LEPTONICA_VERSION" -B "$lep_build" -G Ninja \
    -DCMAKE_BUILD_TYPE=Release \
    -DCMAKE_INSTALL_PREFIX="$lep_install" \
    -DBUILD_SHARED_LIBS=OFF \
    -DBUILD_PROG=OFF \
    -DSW_BUILD=OFF \
    -DCMAKE_DISABLE_FIND_PACKAGE_GIF=ON \
    -DCMAKE_DISABLE_FIND_PACKAGE_JPEG=ON \
    -DCMAKE_DISABLE_FIND_PACKAGE_PNG=ON \
    -DCMAKE_DISABLE_FIND_PACKAGE_TIFF=ON \
    -DCMAKE_DISABLE_FIND_PACKAGE_PkgConfig=ON \
    -DCMAKE_POLICY_VERSION_MINIMUM=3.5 \
    -DCMAKE_C_FLAGS="$c_flags"
  cmake --build "$lep_build" --parallel
  cmake --install "$lep_build"

  # The desktop recipe's options, plus WebAssembly SIMD through the SSE4.1 path.
  # Link: an ES module factory for workers (and Node, for tests), no eval (the
  # site CSP has no unsafe-eval), main run on demand, pdf.ttf embedded.
  local link_flags=(
    -O3
    -sUSE_ZLIB=1
    -sMODULARIZE=1
    -sEXPORT_ES6=1
    -sEXPORT_NAME=createTesseractModule
    "-sENVIRONMENT=worker,node"
    -sDYNAMIC_EXECUTION=0
    -sINVOKE_RUN=0
    -sEXIT_RUNTIME=0
    -sFORCE_FILESYSTEM=1
    -sALLOW_MEMORY_GROWTH=1
    -sINITIAL_MEMORY=64MB
    -sMAXIMUM_MEMORY=4GB
    -sSTACK_SIZE=8MB
    "--embed-file=$BUILD_DIR/tesseract-$TESSERACT_VERSION/tessdata/pdf.ttf@/tessdata/pdf.ttf"
    "${extra_link_flags[@]}"
  )

  emcmake cmake -S "$BUILD_DIR/tesseract-$TESSERACT_VERSION" -B "$tess_build" -G Ninja \
    -DCMAKE_BUILD_TYPE=Release \
    -DCMAKE_PREFIX_PATH="$lep_install" \
    -DLeptonica_DIR="$lep_install/lib/cmake/leptonica" \
    -DBUILD_TRAINING_TOOLS=OFF \
    -DBUILD_TESTS=OFF \
    -DDISABLE_ARCHIVE=ON \
    -DDISABLE_CURL=ON \
    -DDISABLE_TIFF=ON \
    -DOPENMP_BUILD=OFF \
    -DBUILD_SHARED_LIBS=OFF \
    -DGRAPHICS_DISABLED=ON \
    -DENABLE_CCACHE=OFF \
    -DENABLE_PRECOMPILED_HEADERS=OFF \
    -DHAVE_AVX=OFF \
    -DHAVE_AVX2=OFF \
    -DHAVE_AVX512F=OFF \
    -DHAVE_FMA=OFF \
    -DHAVE_SSE4_1=ON \
    -DCMAKE_C_FLAGS="$c_flags" \
    -DCMAKE_CXX_FLAGS="$cxx_flags" \
    -DCMAKE_EXE_LINKER_FLAGS="${link_flags[*]}" \
    -DCMAKE_POLICY_VERSION_MINIMUM=3.5
  cmake --build "$tess_build" --parallel --target tesseract

  mkdir -p "$OUT_DIR"
  cp "$tess_build/bin/tesseract.wasm" "$OUT_DIR/$out_base.wasm"
  # The toolchain names the factory .js although EXPORT_ES6 makes it an ES module;
  # it names both its .wasm and (for pthreads) worker self-URL after the build output.
  sed "s/tesseract\\.wasm/$out_base.wasm/g; s/tesseract\\.js/$out_base.mjs/g" \
    "$tess_build/bin/tesseract.js" > "$OUT_DIR/$out_base.mjs"
  grep -q "$out_base.wasm" "$OUT_DIR/$out_base.mjs"
  if grep -q 'tesseract\.js' "$OUT_DIR/$out_base.mjs"; then
    echo "Error: unrewritten tesseract.js reference in $OUT_DIR/$out_base.mjs" >&2
    exit 1
  fi
}

# 1. Universal single-threaded SIMD128 build (Web + Safari + desktop fallback).
st_c_flags="-O3 -msimd128 -sUSE_ZLIB=1 $prefix_map"
st_cxx_flags="-O3 -msimd128 -DTESSERACT_IMAGEDATA_AS_PIX -sUSE_ZLIB=1 $prefix_map"
build_variant "single" "evb-tesseract" "$st_c_flags" "$st_cxx_flags" \
  "-sEXPORTED_RUNTIME_METHODS=callMain,FS,stackSave,stackRestore"

# 2. Desktop V8 threaded SIMD128 + Relaxed SIMD build (shared memory + pthreads).
mt_c_flags="-O3 -msimd128 -mrelaxed-simd -pthread -sUSE_ZLIB=1 $prefix_map"
mt_cxx_flags="-O3 -msimd128 -mrelaxed-simd -pthread -DTESSERACT_IMAGEDATA_AS_PIX -sUSE_ZLIB=1 $prefix_map"
build_variant "threads" "evb-tesseract-threads" "$mt_c_flags" "$mt_cxx_flags" \
  -msimd128 \
  -mrelaxed-simd \
  -pthread \
  -sDEFAULT_PTHREAD_STACK_SIZE=1MB \
  "-sEXPORTED_RUNTIME_METHODS=callMain,FS,stackSave,stackRestore,PThread" \
  "-sPTHREAD_POOL_SIZE=Module.evbPthreadPoolSize"

# Lower bulk memory instructions (memory.copy / memory.fill) in the threaded
# module to avoid V8 shared-memory growth traps across threads.
node --input-type=module -e '
import { readFileSync, writeFileSync } from "node:fs";
import { pathToFileURL } from "node:url";
const [target, lowerScript] = process.argv.slice(1);
const { lowerWasmBulkMemory, countWasmBulkMemory } = await import(pathToFileURL(lowerScript).href);
const original = readFileSync(target);
const before = countWasmBulkMemory(original);
const { bytes } = lowerWasmBulkMemory(original);
const after = countWasmBulkMemory(bytes);
if (after.copy !== 0 || after.fill !== 0) {
  throw new Error(`Expected 0 bulk-memory instructions after lowering, got ${JSON.stringify(after)}`);
}
writeFileSync(target, bytes);
console.log(`Lowered ${target}: copy ${before.copy}->0, fill ${before.fill}->0`);
' "$OUT_DIR/evb-tesseract-threads.wasm" "$SCRIPT_DIR/lib/lower-wasm-bulk-memory.mjs"

shasum -a 256 \
  "$OUT_DIR/evb-tesseract.mjs" \
  "$OUT_DIR/evb-tesseract.wasm" \
  "$OUT_DIR/evb-tesseract-threads.mjs" \
  "$OUT_DIR/evb-tesseract-threads.wasm"
