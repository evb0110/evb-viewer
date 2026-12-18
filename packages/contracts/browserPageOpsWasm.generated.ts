// Constants retained from the retired evb-pdf-page-ops WASM ABI that still frame
// viewer slices (evb-pdf-reader / evb-pdf-tile) and shared PDF contract bounds.

export const MAX_BUFFER_BYTES = 2147483647;
export const RESPONSE_VIEWER_SLICE = 12;
export const MAX_U32 = 4294967295;
export const MAX_CATALOG_ENTRIES = 100000;

export const BYTES_HEADER = {
    kind: 0,
    dataLength: 4,
    bytes: 8,
} as const;
