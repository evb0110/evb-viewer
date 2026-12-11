// Generated from the evb-pdf-image-combine Rust types; do not edit.
// Regenerate with `EVB_UPDATE_GENERATED=1 cargo test --manifest-path native/Cargo.toml -p evb-pdf-image-combine generated_wasm_host_typescript_is_current`.

export type HostBuildPdfRequest = { defaultDpi?: number | null, maxPages: number, maxPixels: number, maxBilevelPixels?: number, maxOutputBytes: number, allowLargeOutput: boolean, maxInputBytes: number, maxTiffFrames: number, maxOpenInputFds: number, maxInFlightBytes: number, maxExclusivePageBytes?: number | null, provenanceStampHex?: string | null, imagePageWidthPoints?: number | null, sparseFiller?: HostSparseFiller | null, mode: HostPagesMode, };

export type HostBuildPdfResponse = { pageCount: number, processedSpecs: number, bytesWritten: number, peakOpenFds: number, peakInFlightBytes: number, exclusiveAdmissions: number, };

export type HostCombineRequest = { operation: HostOperation, };

export type HostCombineTiffRequest = { items: Array<HostTiffItem>, dpi?: number | null, maxPages: number, maxPixels: number, maxOpenInputFds: number, maxInFlightBytes: number, maxExclusivePageBytes?: number | null, };

export type HostConvertFormat = "png" | "jpeg" | "tiff-single";

export type HostConvertImageRequest = { format: HostConvertFormat, sourceIndex: number, fileName: string, dpi?: number | null, jpegQuality?: number | null, maxPixels: number, maxOpenInputFds: number, maxInFlightBytes: number, maxExclusivePageBytes?: number | null, };

export type HostConvertImageResponse = { width: number, height: number, channels: number, bytesWritten: number, };

export type HostImageItem = { sourceIndex: number, fileName: string, rotationDegrees?: number, };

export type HostNamedSource = { key: string, sourceIndex: number, fileName: string, };

export type HostOperation = { "kind": "build-pdf" } & HostBuildPdfRequest | { "kind": "combine-tiff" } & HostCombineTiffRequest | { "kind": "convert-image" } & HostConvertImageRequest | { "kind": "probe-netpbm", sourceIndex: number, maxPixels: number, } | { "kind": "prepare-page" } & HostPreparePageRequest | { "kind": "pdf-session-begin" } & HostPdfSessionBeginRequest | { "kind": "pdf-session-finish" } | { "kind": "pdf-session-abort" } | { "kind": "read-source-range", sourceIndex: number, offset: number, len: number, };

export type HostPagesMode = { "kind": "images", items: Array<HostImageItem>, } | { "kind": "compact-manifest", sources: Array<HostNamedSource>, lines: Array<string>, };

export type HostPdfSessionBeginRequest = { totalSpecs: number, maxPages: number, maxOutputBytes: number, allowLargeOutput: boolean, provenanceStampHex?: string | null, imagePageWidthPoints?: number | null, sparseFiller?: HostSparseFiller | null, };

export type HostPreparePageRequest = { defaultDpi?: number | null, maxPixels: number, maxBilevelPixels?: number, maxInputBytes: number, maxTiffFrames: number, maxOpenInputFds: number, maxInFlightBytes: number, maxExclusivePageBytes?: number | null, spec: HostSinglePageSpec, };

export type HostSinglePageSpec = { "kind": "image", item: HostImageItem, } | { "kind": "compact-line", lineNumber: number, pageNumber: number, sources: Array<HostNamedSource>, line: string, };

export type HostSparseFiller = { afterPageSpecs: number, byteLength: number, };

export type HostTiffItem = { sourceIndex: number, fileName: string, };

export type NetpbmProbe = { magic: string, width: number, height: number, dataOffset: number, nonWhiteRatio: number, darkRatio: number, colorRatio: number, maxDarkRunRatio: number, minChannel: number, maxChannel: number, blackRatio: number, maxBlackRunRatio: number, dominantColor: [number, number, number], };
