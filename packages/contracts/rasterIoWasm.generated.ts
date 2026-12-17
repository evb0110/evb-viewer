// Generated from the evb-raster-io Rust WASM entry; do not edit.
// Regenerate with `EVB_UPDATE_GENERATED=1 cargo test --manifest-path native/Cargo.toml -p evb-raster-io --features wasm --locked generated_wasm_typescript_is_current`.
// Header field offsets are in bytes; multi-byte fields are little-endian.

export const RASTER_IO_REQUEST_VERSION = 1;
export const RASTER_IO_REQUEST_HEADER_BYTES = 12;
export const RASTER_IO_REQUEST_HEADER_VERSION_OFFSET = 0;
export const RASTER_IO_REQUEST_HEADER_OP_OFFSET = 1;
export const RASTER_IO_REQUEST_HEADER_RESERVED_OFFSET = 2;
export const RASTER_IO_REQUEST_HEADER_WIDTH_OFFSET = 4;
export const RASTER_IO_REQUEST_HEADER_HEIGHT_OFFSET = 8;
export const RASTER_IO_OP_ENCODE_RGB_PNG_FAST = 1;
export const RASTER_IO_OP_ENCODE_RGBA_TIFF_STRIP_DEFLATE = 2;
export const RASTER_IO_OP_DECODE_PNG = 3;
export const RASTER_IO_OP_ENCODE_PNG = 4;
export const RASTER_IO_OP_DECODE_TIFF = 5;
export const RASTER_IO_OP_ENCODE_TIFF = 6;
