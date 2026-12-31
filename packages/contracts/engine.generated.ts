// Generated from evb-engine by the generated_typescript test.

export type ConvertOptions = { settings: object, pages?: Array<number>, range?: [number, number], detection?: boolean, review?: object, preview?: number, previewStage?: PreviewStage, previewDpi?: number, diagnostics?: boolean, diagnosticMaskPages?: Array<number>, calibrate?: boolean, };

export type Coverage = { pageCount: number, pagesScanned: number, pagesWritten: number, truncated: boolean, incompleteText?: boolean, missingTextPageSample: Array<number>, };

export type DetectOptions = { settings: object, };

export type DisabledAction = { input: number, action: FormAction, };

export type DjvuDocFileReport = { id: string, name: string, title: string, type: 'page' | 'include' | 'thumbnail' | 'shared-anno', pageNumber: number | null, size: number, };

export type DjvuDocInfoReport = { pageCount: number, docType: 'single' | 'bundled' | 'indirect' | 'old-bundled' | 'old-indexed' | 'unknown', hasOutline: boolean, files: Array<DjvuDocFileReport>, sourceDpi: number, };

export type DjvuOptions = { components?: Array<string>, pageNumbers?: Array<number>, pdfStrategy?: 'direct' | 'auto' | 'compact-djvu-aware', subsample?: number, preserveBookmarks?: boolean, reportSourceText?: boolean, maxOutputBytes?: number,
/**
 * False for a job that will never be resumed. Absent means true.
 */
resumable?: boolean, };

export type DjvuOutlineItemReport = { title: string, url: string, children: Array<DjvuOutlineItemReport>, };

export type DjvuOutlineReport = { raw: Array<DjvuOutlineItemReport>, pageComponents: { [key in string]: number }, pageCount: number, };

export type DjvuPageInfoReport = { width: number, height: number, rawWidth: number, rawHeight: number, dpi: number, rotation: 0 | 90 | 180 | 270, pageType: 'bitonal' | 'photo' | 'compound' | 'unknown', };

export type DjvuPageSizeReport = { width: number, height: number, dpi: number, };

export type DjvuPageTextReport = { text: string, pageWidth: number, pageHeight: number, zones: Array<DjvuTextZoneReport>, };

export type DjvuReadOptions = { task: DjvuReadTask, components?: Array<string>, };

export type DjvuReadReport = { "op": "doc-info", "value": DjvuDocInfoReport } | { "op": "page-info", "value": DjvuPageInfoReport } | { "op": "page-sizes", "value": Array<DjvuPageSizeReport> } | { "op": "outline", "value": DjvuOutlineReport } | { "op": "metadata", "value": { [key in string]: string } } | { "op": "has-text", "value": boolean } | { "op": "page-text", "value": DjvuPageTextReport } | { "op": "render-page", "value": DjvuRenderPageReport };

export type DjvuReadTask = { "op": "doc-info" } | { "op": "page-info", pageNumber: number, } | { "op": "page-sizes", pageNumbers?: Array<number>, } | { "op": "outline" } | { "op": "metadata" } | { "op": "has-text" } | { "op": "page-text", pageNumber: number, includeZones: boolean, } | { "op": "render-page", pageNumber: number, format: DjvuRenderFormat, mode?: DjvuRenderMode, subsample?: number, targetWidthPx?: number, targetHeightPx?: number, };

export type DjvuRenderFormat = "png" | "ppm" | "pgm" | "pbm";

export type DjvuRenderMode = "color" | "black" | "mask" | "background" | "foreground";

export type DjvuRenderPageReport = { width: number, height: number, present: boolean, };

export type DjvuReport = { pageCount: number, strategy: 'direct' | 'compact-djvu-aware', sourceTextNotPreserved: boolean,
/**
 * The DjVu's own page numbers.
 */
sourceTextLostPages: Array<number>, unresolvedBookmarks: number, };

export type DjvuTextZoneReport = { type: string, lineId: number, xmin: number, ymin: number, xmax: number, ymax: number, text: string, };

export type Event = { "type": "progress", completed: number, total: number, phase?: string, page?: number,
/**
 * The input the phase, page and pages belong to, counted from 0.
 */
input?: number, pages?: number, } | { "type": "result", result: JobResult, } | { "type": "error", code: string, message: string, };

export type ExportDpiLimit = { requestedDpi: number, usedDpi: number, pageCount: number, };

export type ExportFile = { suffix: string, offset: number, length: number, };

export type ExportFormat = "jpeg" | "png" | "tiff" | "multipage-tiff" | "zip";

export type ExportOptions = { source: ExportSource, format: ExportFormat, pageNumbers?: Array<number>, desktop: boolean, print?: boolean,
/**
 * The resolution wanted for a print job. The pixel limits may lower it.
 */
printDpi?: number, maxPartBytes?: number, components?: Array<string>, };

export type ExportPageSize = { widthPts: number, heightPts: number, };

export type ExportReport = { files: Array<ExportFile>, pageSizes?: Array<ExportPageSize>, dpiClamped?: ExportDpiLimit, };

export type ExportSource = "pdf" | "djvu" | { "rgba": Array<RasterSize> };

export type FileOperation = "textBoxAppearance" | "saveMutations" | "saveMutationsReported" | "ocrTextLayer" | "parseAnnotationsToSink" | "annotationNameIndex" | "attachedFiles" | "readPageSizesSidecar" | "decryptFile" | "recompressImagesFile" | "replacePageImagesFile" | "splitPagesFile" | "overlayTextFile" | "printLayoutFile" | "embeddedShapeIndex" | "placedImageSource" | "cropFile" | "equalizePageSizes" | "splitPagesInTwo" | "repairPageTreeFile" | "renderScanCleanupRasterFile" | "readPageDisplayList" | "decodePageImageFile" | "readViewerData" | "readViewerSlice" | "renderPageTile" | "extractMrcDecodedFile" | "getPageGeometry" | "readCatalog" | "readOpeningCatalog" | "conformance" | "ocrTextVisibility" | "readPageSizes" | "appendAdmission" | "inspectScanCleanupPdfFile" | "inspectPdfOptimize" | "deletePages" | "deletePagesAndPruneBookmarks" | "extractPages" | "reorderPages" | "insertPages" | "mergePages";

export type Fingerprint = { bytes: number, sha256: string, };

export type FormAction = "calculation" | "formatting" | "validation" | "submit" | "reset" | "button" | "signature" | "xfa" | "script" | "visibility" | "keystroke" | "import" | "field" | "tags";

export type ImageOptions = { names: Array<string>, imagePageWidthPoints?: number, reportSourceText?: boolean,
/**
 * Only counts the pages of the one input, or says why it cannot be combined.
 */
checkOnly?: boolean, };

export type ImageReport = { pageCount: number, sourceTextLost?: Array<LostText>,
/**
 * The inputs, counted from 0, whose list of attached files could not be read in full.
 */
damagedAttachments?: Array<number>, disabledActions?: Array<DisabledAction>, };

export type Job = { "kind": "djvu-to-pdf", "options": DjvuOptions } | { "kind": "djvu-read", "options": DjvuReadOptions } | { "kind": "fingerprint" } | { "kind": "ocr", "options": OcrOptions } | { "kind": "ocr-pages", "options": OcrOptions } | { "kind": "ocr-write", "options": OcrWriteOptions } | { "kind": "ocr-language", "options": [number, number] } | { "kind": "ocr-scan-language", "options": [number, number] } | { "kind": "optimize", "options": OptimizeOptions } | { "kind": "pdf-operation", "options": PdfOptions } | { "kind": "scan-detect", "options": DetectOptions } | { "kind": "scan-convert", "options": ConvertOptions } | { "kind": "pdf-structure", "options": StructureOperation } | { "kind": "search", "options": SearchTask } | { "kind": "images-to-pdf", "options": ImageOptions } | { "kind": "image-export", "options": ExportOptions };

export type JobResult = { output: string | null, } & ({ "kind": "djvu-to-pdf", "report": DjvuReport } | { "kind": "djvu-read", "report": DjvuReadReport } | { "kind": "fingerprint", "report": Fingerprint } | { "kind": "ocr", "report": OcrReport } | { "kind": "ocr-pages", "report": OcrReport } | { "kind": "ocr-write", "report": OcrReport } | { "kind": "ocr-language", "report": LanguageEvidence } | { "kind": "ocr-scan-language", "report": LanguageEvidence } | { "kind": "optimize", "report": OptimizeReport } | { "kind": "pdf-operation", "report": PdfReport } | { "kind": "scan-detect", "report": ScanReport } | { "kind": "scan-convert", "report": ScanReport } | { "kind": "pdf-structure", "report": StructureReport } | { "kind": "search", "report": SearchReport } | { "kind": "images-to-pdf", "report": ImageReport } | { "kind": "image-export", "report": ExportReport });

export type JsonValue = number | string | boolean | Array<JsonValue> | { [key in string]: JsonValue } | null;

export type LanguageEvidence = "Empty" | "Uncertain" | { "Suggested": string } | { "Scan": string };

export type LostText = {
/**
 * Its place among the inputs, from zero.
 */
input: number,
/**
 * Its own page numbers.
 */
pages: Array<number>, };

export type OcrDiagnostic = { code: OcrDiagnosticCode, severity: OcrDiagnosticSeverity, message: string, pageNumber?: number, };

export type OcrDiagnosticCode = "OCR_PREPROCESSING_UNAVAILABLE" | "OCR_PREPROCESSING_FAILED" | "OCR_PREPROCESSING_GEOMETRY_CHANGED" | "OCR_SOURCE_DPI_LIMITED" | "OCR_EXISTING_TEXT_SKIPPED" | "OCR_EARLY_PRINT_UNAVAILABLE" | "OCR_NO_TEXT_RECOGNIZED";

export type OcrDiagnosticSeverity = "info" | "warning";

export type OcrOptions = { pages: OcrPageSelection,
/**
 * Model codes corresponding 1-to-1 with `request.inputs[1..]`.
 */
models: Array<string>, renderDpi?: number, qualityProfile?: OcrQualityProfile,
/**
 * Omitted skips scan-cleanup preprocessing; `off` runs polarity-only;
 * `clean` runs full OCR scan cleanup.
 */
preprocessingMode?: OcrPreprocessingMode, pageSegmentationMode?: number, supersessionPolicy?: OcrSupersessionPolicy, replaceAllAcknowledged?: boolean,
/**
 * Preflight mode: runs existing-text selection only (using `models: []`)
 * and reports `outcome: "selected"` with `neededModels` and `optionalModels`
 * or `outcome: "no-pages-to-process"` without recognizing or writing output.
 */
selectOnly?: boolean, };

export type OcrOutcome = "written" | "recognized" | "selected" | "no-pages-to-process" | "no-text-recognized" | "failed";

export type OcrPageRange = { firstPage: number, lastPage: number, };

export type OcrPageRequest = { pageNumber: number, languages: Array<string>, };

export type OcrPageSelection = { "kind": "all", pageCount?: number, languages: Array<string>, } | { "kind": "range", firstPage: number, lastPage: number, languages: Array<string>, } | { "kind": "ranges", ranges: Array<OcrPageRange>, languages: Array<string>, } | { "kind": "pages", pages: Array<OcrPageRequest>, };

export type OcrPreprocessingMode = "off" | "clean";

export type OcrQualityProfile = "balanced" | "accurate" | "poor-scan";

export type OcrReport = { outcome: OcrOutcome, pageCount: number, requestedPages: number, recognizedPages: number, noTextPages?: number, keptPages?: number, neededModels: Array<string>, optionalModels: Array<string>, errors: Array<string>, diagnostics: Array<OcrDiagnostic>, omittedCount: number, resultSha256?: string, };

export type OcrSupersessionPolicy = "missing-only" | "replace-evb" | "replace-all";

export type OcrWriteOptions = {
/**
 * The page of that PDF for each `page-N.json` in `inputs[1..]`.
 */
pages: Array<number>, supersessionPolicy: OcrSupersessionPolicy, };

export type OptimizeColor = "original" | "grayscale" | "blackAndWhite";

export type OptimizeDiagnostics = { replacedPages: number, recompressedImages: number, flateConvertedImages: number, losslessJpegStripped: number, losslessBilevelReencoded: number, thumbnailsStripped: number, changedPageNumbers: Array<number>, };

export type OptimizeMode = "lossless" | "lossy";

export type OptimizeOptions = { preset: OptimizePreset, settings?: OptimizeOverrides, removePdfa?: boolean,
/**
 * Original document bytes when the supplied input is a repaired copy.
 * Only the smaller-than-original comparison uses this value.
 */
comparisonBytes?: number, };

export type OptimizeOutcome = "ready" | "not-smaller" | "invalid";

export type OptimizeOverrides = { mode?: OptimizeMode, maxDpi?: number | null, jpegQuality?: number, imageScale?: number, colorMode?: OptimizeColor, scope?: OptimizeScope, recompressFlateImages?: boolean, losslessImageOptimization?: boolean, stripThumbnails?: boolean, };

export type OptimizePreset = "lossless" | "highQuality" | "balancedScanned" | "smallScanned" | "blackAndWhite" | "custom";

export type OptimizeReport = { outcome: OptimizeOutcome, preset: OptimizePreset, originalBytes: number, optimizedBytes: number, optimizedPages: number, pageCount: number, diagnostics: OptimizeDiagnostics, validationError: string | null, warnings: Array<string>, };

export type OptimizeScope = "all" | "embeddedImagesOnly";

export type PdfOptions = { operation: FileOperation, pages?: Array<number>, afterPage?: number, payload?: unknown, };

export type PdfReport = { pageCount: number, bytes: number, appended: boolean, data: unknown, };

export type PreviewStage = "raw" | "cleaned";

export type RasterSize = { width: number, height: number, dpiX: number, dpiY: number, };

export type Request = { inputs: Array<string>, scratch: string, job: Job, cores?: number, memoryMb?: number, totalMb?: number, scratchLimit?: number, };

export type ScanReport = { pageCount: number, summary?: ScanSummary, preview?: JsonValue, resolvedPlanSha256?: string, placementAnchorSummary?: JsonValue, placementAnchors?: JsonValue, matchedSizeReview?: JsonValue, outputMappings: Array<JsonValue>, perPageStreamSizes: Array<JsonValue>, };

export type ScanSummary = { sourceTextOmission?: JsonValue, annotationsOutsideCrop?: JsonValue, flatteningSkipped?: JsonValue, inputPages: number, outputPages: number, spreadsSplit: number, offcutsDiscarded: number, deskewSkipped: number, cropSkipped: number, excludedPages: number, blankPagesSkipped: number, accessibilityTagsRemoved?: boolean, signedSource?: boolean, omittedAttachments?: Array<string>, warnings: Array<string>, warningEvents: Array<JsonValue>, };

export type SearchExcerpt = { prefix: boolean, suffix: boolean, before: string, match: string, after: string, };

export type SearchMatch = { pageNumber: number, pageMatchIndex: number, matchIndex: number, startOffset: number, endOffset: number, excerpt: SearchExcerpt, };

export type SearchReport = { "op": "cleared" } | { "op": "stale" } | { "op": "coverage", "value": Coverage } | { "op": "matches", "value": SearchResponse } | { "op": "text", "value": number };

export type SearchResponse = { results: Array<SearchMatch>, truncated: boolean, pageCount: number, coverage: Coverage, };

export type SearchTask = { "op": "clear" } | { "op": "index", revision: string, pageCount: number | null, } | { "op": "lookup", revision: string, query: WireSearchQuery | null, } | { "op": "pages", revision: string, offset: number, length: number, query: WireSearchQuery, } | { "op": "text", purpose: TextPurpose, pages: Array<number>, };

export type StructureOperation = { "kind": "check" } | { "kind": "page-count" } | { "kind": "rewrite" } | { "kind": "conformance-repair" } | { "kind": "lossless-rewrite" } | { "kind": "optimize-rewrite", recompress: boolean, } | { "kind": "assemble-pages", primary: number | null, selections: Array<StructureSelection>, coalesce: boolean, };

export type StructureReport = { pageCount: number, warnings: Array<string>, pagesMissing?: boolean, };

export type StructureSelection = { input: number, range: string | null, };

export type TextPurpose = "catalog" | "visible-search" | "ocr-probe" | "appended-boxes";

export type WireResultOffset = number | string;

export type WireSearchQuery = { query: string, limit: number | null, contextChars: number | null, resultOffset: WireResultOffset | null, matchCase: boolean, wholeWord: boolean, useRegex: boolean, pages: Array<number> | null, };
