/** The pinned DjVuLibre WASM engine build (matches `PREBUILT_WASM_FILES` in `scripts/wasm-artifacts.mjs`). */
export const DJVU_ENGINE_REVISION = '3.5.30-r2';
export const DJVU_ENGINE_WASM_PATH = `/wasm/evb-djvulibre.wasm?revision=${DJVU_ENGINE_REVISION}`;

const MIB = 1024 * 1024;

/** Minimum resident-memory broker charge for a DjVu page render (128 MiB). */
export const DJVU_RENDER_MIN_RESIDENT_BYTES = 128 * MIB;
/** Fixed baseline resident overhead for a DjVu page render (96 MiB). */
export const DJVU_RENDER_BASE_RESIDENT_BYTES = 96 * MIB;
/** Measured per-pixel linear + working-set slope for direct-write DjVu page renders. */
export const DJVU_RENDER_BYTES_PER_PIXEL = 6.5;
/** Pages charged above 512 MiB render one at a time across the desktop pool. */
export const DJVU_RENDER_SERIALIZE_THRESHOLD_BYTES = 512 * MIB;

/**
 * Estimates resident memory bytes for a DjVu `renderPageToFile` call from the
 * target raster pixel count: `max(128 MiB, 96 MiB + 6.5 * targetPixels)`.
 */
export function estimateDjvuRenderResidentBytes(targetPixels: number | null | undefined): number {
    if (typeof targetPixels !== 'number' || !Number.isFinite(targetPixels) || targetPixels <= 0) {
        return DJVU_RENDER_MIN_RESIDENT_BYTES;
    }
    return Math.max(
        DJVU_RENDER_MIN_RESIDENT_BYTES,
        Math.ceil(DJVU_RENDER_BASE_RESIDENT_BYTES + DJVU_RENDER_BYTES_PER_PIXEL * targetPixels),
    );
}
