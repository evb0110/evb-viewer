// Generated from evb-engine by the generated_typescript test.

export type DjvuOptions = { components?: Array<string>, pageNumbers?: Array<number>, pdfStrategy?: 'direct' | 'auto' | 'compact-djvu-aware', subsample?: number, preserveBookmarks?: boolean, reportSourceText?: boolean, maxOutputBytes?: number, };

export type DjvuReport = { pageCount: number, strategy: 'direct' | 'compact-djvu-aware', sourceTextNotPreserved: boolean, };

export type Event = { "type": "progress", completed: number, total: number, } | { "type": "result", result: JobResult, } | { "type": "error", code: string, message: string, };

export type Fingerprint = { bytes: number, sha256: string, };

export type ImageOptions = { names: Array<string>, imagePageWidthPoints?: number, };

export type ImageReport = { pageCount: number, };

export type Job = { "kind": "djvu-to-pdf", "options": DjvuOptions } | { "kind": "fingerprint" } | { "kind": "optimize", "options": OptimizeOptions } | { "kind": "pdf-structure", "options": StructureOperation } | { "kind": "images-to-pdf", "options": ImageOptions };

export type JobResult = { output: string | null, } & ({ "kind": "djvu-to-pdf", "report": DjvuReport } | { "kind": "fingerprint", "report": Fingerprint } | { "kind": "optimize", "report": OptimizeReport } | { "kind": "pdf-structure", "report": StructureReport } | { "kind": "images-to-pdf", "report": ImageReport });

export type OptimizeColor = "original" | "grayscale" | "blackAndWhite";

export type OptimizeDiagnostics = { replacedPages: number, recompressedImages: number, flateConvertedImages: number, losslessJpegStripped: number, losslessBilevelReencoded: number, thumbnailsStripped: number, linearizeRequested: boolean, changedPageNumbers: Array<number>, };

export type OptimizeMode = "lossless" | "lossy";

export type OptimizeOptions = { preset: OptimizePreset, settings?: OptimizeOverrides, removePdfa?: boolean, };

export type OptimizeOutcome = "ready" | "not-smaller" | "invalid";

export type OptimizeOverrides = { mode?: OptimizeMode, maxDpi?: number | null, jpegQuality?: number, imageScale?: number, colorMode?: OptimizeColor, scope?: OptimizeScope, recompressFlateImages?: boolean, losslessImageOptimization?: boolean, stripThumbnails?: boolean, linearize?: boolean, };

export type OptimizePreset = "lossless" | "highQuality" | "balancedScanned" | "smallScanned" | "blackAndWhite" | "custom";

export type OptimizeReport = { outcome: OptimizeOutcome, preset: OptimizePreset, originalBytes: number, optimizedBytes: number, optimizedPages: number, pageCount: number, diagnostics: OptimizeDiagnostics, validationError: string | null, warnings: Array<string>, };

export type OptimizeScope = "all" | "embeddedImagesOnly";

export type Request = { inputs: Array<string>, scratch: string, job: Job, cores?: number, memoryMb?: number, };

export type StructureOperation = { "kind": "check" } | { "kind": "page-count" } | { "kind": "rewrite" } | { "kind": "conformance-repair" } | { "kind": "lossless-rewrite" } | { "kind": "optimize-rewrite", recompress: boolean, } | { "kind": "assemble-pages", primary: number | null, selections: Array<StructureSelection>, coalesce: boolean, } | { "kind": "rotate", rotations: Array<StructureRotation>, } | { "kind": "inspect", objects: Array<string>, };

export type StructureReport = { pageCount: number, warnings: Array<string>, };

export type StructureRotation = { degrees: number, range: string, };

export type StructureSelection = { input: number, range: string | null, };
