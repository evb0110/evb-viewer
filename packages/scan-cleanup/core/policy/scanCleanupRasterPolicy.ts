import {isRecord} from '@contracts/runtimeGuards';
import {
    detectPageRasterFromPageSize,
    detectSourceDpiFromPageSizes,
    normalizeScanCleanupUserUnit,
    scaleDetectedPageRasterForUserUnit,
    scaleScanCleanupSourceDpiForUserUnit,
    type IPdfPageSize,
    type IScanCleanupPageRasterSource,
    type IScanCleanupRasterRenderLimits,
} from '@evb/scan-cleanup/core/types';
import {SCAN_CLEANUP_MAX_DIMENSION_PX} from '@contracts/scan-cleanup/inputLimits';
import type {IScanCleanupAlternateViewInput} from '@evb/scan-cleanup/core/policy/assembleNativeScanCleanupManifest';
import type {IScanCleanupManifestPageFacts} from '@evb/scan-cleanup/core/policy/scanCleanupManifestPagePolicy';
import type {INativeScanCleanupOptionsV3} from '@contracts/scan-cleanup/nativeProtocolV3';
import type {IScanCleanupRasterRow} from '@evb/scan-cleanup/core/sourceRasterFacts';

/*
 * Page geometry and raster resolution, decided from a page's geometry record
 * alone. Desktop reads that record from the page-size sidecar and the browser
 * from the same Rust reader over WebAssembly; both render, detect and preview
 * a page at the resolutions these functions choose. No I/O lives here.
 */

export const DETECTION_DPI = 150;
export const PREVIEW_DPI = DETECTION_DPI;

const BILEVEL_ENLARGEMENT_TARGET_DPI = 600;
const BILEVEL_ENLARGEMENT_MIN_SCALE = 1.25;
const BILEVEL_ENLARGEMENT_MAX_SCALE = 4;
const BILEVEL_ENLARGEMENT_MAX_LEAF_PIXELS = 24_000_000;

/**
 * The pixels the engine thresholds when it enlarges a low-DPI continuous-tone
 * B&W page before thresholding (native `admit_bilevel_enlargement`): towards
 * 600 dpi, at most four times its own grid. 0 when the page's options keep it
 * on its own grid: only the Otsu route, which Auto takes, outside OCR, matched
 * canvases and dewarp is enlarged. A spread's two leaves render together, each
 * within its own pixel budget, so the page is counted as two half-page leaves,
 * an upper bound for a single page too.
 */
export function resolveScanCleanupBilevelEnlargementPixels(
    pagePixels: number,
    options: Pick<
        INativeScanCleanupOptionsV3,
        | 'dpi'
        | 'outputMode'
        | 'binarization'
        | 'matchPageSize'
        | 'ocrMode'
        | 'ocrPolarityOnly'
        | 'sourceHasBilevelLayer'
        | 'dewarp'
        | 'maxPixels'
    > &
        Partial<Pick<INativeScanCleanupOptionsV3, 'cropContent' | 'margins'>>,
    pageDimensions?: {widthPx: number; heightPx: number},
) {
    const eligible =
        (options.outputMode === 'bw' || options.outputMode === 'auto') &&
        (options.binarization === 'auto' || options.binarization === 'otsu') &&
        !options.matchPageSize &&
        !options.ocrMode &&
        options.ocrPolarityOnly !== true &&
        options.sourceHasBilevelLayer !== true &&
        !options.dewarp;
    const scale = Math.min(BILEVEL_ENLARGEMENT_TARGET_DPI / options.dpi, BILEVEL_ENLARGEMENT_MAX_SCALE);
    if (!eligible || !(options.dpi < BILEVEL_ENLARGEMENT_TARGET_DPI - 1) || !(scale >= BILEVEL_ENLARGEMENT_MIN_SCALE)) {
        return 0;
    }
    const leafCap = Math.min(options.maxPixels, BILEVEL_ENLARGEMENT_MAX_LEAF_PIXELS);
    let marginX = 0;
    let marginY = 0;
    if (options.cropContent !== false && options.margins) {
        const pxPerMm = options.dpi / 25.4;
        marginX = Math.max(0, (options.margins.leftMm + options.margins.rightMm) * pxPerMm);
        marginY = Math.max(0, (options.margins.topMm + options.margins.bottomMm) * pxPerMm);
    }
    const baseWidth = pageDimensions?.widthPx ?? Math.sqrt(Math.max(0, pagePixels));
    const baseHeight = pageDimensions?.heightPx ?? Math.sqrt(Math.max(0, pagePixels));
    const paddedPixels = marginX > 0 || marginY > 0 ? (baseWidth + 2 * marginX) * (baseHeight + marginY) : Math.ceil(pagePixels);
    // An off-center split or a content crop can shrink a large sheet into the
    // enlargement band, and added margins can grow a small sheet's leaves.
    return Math.min(Math.ceil(paddedPixels * scale * scale), 2 * Math.ceil(leafCap));
}

/**
 * The page view's presented physical size in PDF points (1/72 inch), applying
 * both display rotation and `/UserUnit`. Shared across analysis, preview,
 * conversion, matched canvases, and detail admission on desktop and browser.
 */
export function resolveScanCleanupPhysicalPageSize(pageSize: Pick<IPdfPageSize, 'widthPoints' | 'heightPoints' | 'rotation' | 'userUnit'>) {
    const userUnit = normalizeScanCleanupUserUnit(pageSize.userUnit);
    const swapsAxes = Math.abs(Math.round(pageSize.rotation / 90)) % 2 === 1;
    return {
        widthPoints: (swapsAxes ? pageSize.heightPoints : pageSize.widthPoints) * userUnit,
        heightPoints: (swapsAxes ? pageSize.widthPoints : pageSize.heightPoints) * userUnit,
        userUnit,
        swapsAxes,
    };
}

/**
 * The DPI of one page's canonical analysis plane. Detection classifies a page
 * on it, and preview and final cleanup route the same page on it, so it is a
 * function of the page's geometry record alone, which every stage reads from
 * the same page-size reader: 150 DPI, never finer than the page's full-page
 * scan (rendering a 72-ppi scan at 150 only interpolates pixels), and coarse
 * enough for the raster to fit the cap every producer and reader applies. A
 * page without a full-page image keeps 150: a smaller image on it says nothing
 * about the resolution the rest of the page needs.
 */
export function resolveScanCleanupAnalysisDpi(pageSize: IPdfPageSize | undefined) {
    const sourceDpi = pageSize === undefined ? undefined : detectPageRasterFromPageSize(pageSize)?.dpi;
    let dpi =
        sourceDpi !== undefined && Number.isFinite(sourceDpi) && sourceDpi >= 1
            ? Math.min(DETECTION_DPI, Math.floor(sourceDpi))
            : DETECTION_DPI;
    if (pageSize === undefined) {
        return dpi;
    }
    const physical = resolveScanCleanupPhysicalPageSize(pageSize);
    const pageArea = physical.widthPoints * physical.heightPoints;
    if (!Number.isFinite(pageArea) || pageArea <= 0) {
        return dpi;
    }
    dpi = Math.max(
        1,
        Math.min(
            dpi,
            Math.floor(72 * Math.sqrt(SCAN_CLEANUP_RASTER_MAX_PIXELS / pageArea)),
            Math.floor((72 * SCAN_CLEANUP_MAX_DIMENSION_PX) / Math.max(physical.widthPoints, physical.heightPoints)),
        ),
    );
    // Rendered dimensions round up, so the closed form can overshoot by a row.
    for (;;) {
        const limits = resolveScanCleanupRasterRenderLimits(pageSize, dpi);
        if (dpi === 1 || limits.expectedWidthPx * limits.expectedHeightPx <= SCAN_CLEANUP_RASTER_MAX_PIXELS) {
            return dpi;
        }
        dpi -= 1;
    }
}
// Native mode selection, preview, and final rendering share this canonical
// analysis grid. The separate working raster remains free to follow source DPI.
const BASE_PREVIEW_MAX_PIXELS = 4_000_000;

/**
 * Binary cleanup needs the source's stroke samples even though the UI presents
 * the result on the smaller preview canvas. Thresholding the already reduced
 * 150-DPI raster loses subpixel stroke evidence and makes neighboring words
 * alternate between heavy and light. Native therefore cleans binary-capable
 * previews at up to 2x the display DPI; the renderer's ordinary placement
 * downsample is the same final step used when a 300-DPI conversion is viewed.
 * Tonal previews keep the inexpensive display grid because they do not
 * threshold those samples.
 */
export function resolvePreviewProcessingDpi({
    displayDpi,
    outputMode,
    sourceDpi,
}: {
    displayDpi: number;
    outputMode: 'bw' | 'color' | 'grayscale' | 'mixed' | undefined;
    sourceDpi: number;
}) {
    const binaryCapable = outputMode === undefined || outputMode === 'bw' || outputMode === 'mixed';
    if (!binaryCapable) {
        return displayDpi;
    }
    return Math.max(displayDpi, Math.floor(Math.min(sourceDpi, displayDpi * 2)));
}

export function resolvePagePreviewDpi(pageSize: IPdfPageSize, requestedDpi: number) {
    const physical = resolveScanCleanupPhysicalPageSize(pageSize);
    const pageAreaPoints = physical.widthPoints * physical.heightPoints;
    if (!Number.isFinite(pageAreaPoints) || pageAreaPoints <= 0) {
        return requestedDpi;
    }
    const pixelBoundDpi = 72 * Math.sqrt(BASE_PREVIEW_MAX_PIXELS / pageAreaPoints);
    return Math.max(1, Math.floor(Math.min(requestedDpi, pixelBoundDpi)));
}

/** Resolve one page's bounded preview raster DPI without a page-sized plan. */
export function resolveScanCleanupPagePreviewDpi(pageSize: IPdfPageSize, sourceDpi: number | null | undefined) {
    const normalizedSourceDpi = Number.isFinite(sourceDpi) && (sourceDpi ?? 0) > 0 ? sourceDpi! : PREVIEW_DPI;
    return resolvePagePreviewDpi(pageSize, Math.min(PREVIEW_DPI, normalizedSourceDpi));
}

export function resolvePreviewRasterPlan(
    pageSizes: readonly IPdfPageSize[] | null,
    sourceDpiByPage: ReadonlyMap<number, number> = new Map(),
) {
    const detected = pageSizes === null ? null : detectSourceDpiFromPageSizes(pageSizes);
    const pageDpiByNumber = new Map<number, number>();
    for (const pageSize of pageSizes ?? []) {
        const sourceRaster = detected?.getPageRaster(pageSize.pageNumber);
        if (!(sourceRaster instanceof Promise) && sourceRaster !== undefined) {
            pageDpiByNumber.set(pageSize.pageNumber, sourceRaster.dpi);
        }
    }
    let documentDpi = detected?.documentDpi ?? 0;
    for (const [pageNumber, sourceDpi] of sourceDpiByPage) {
        if (!Number.isFinite(sourceDpi) || sourceDpi <= 0) {
            continue;
        }
        pageDpiByNumber.set(pageNumber, Math.max(pageDpiByNumber.get(pageNumber) ?? 0, sourceDpi));
        documentDpi = Math.max(documentDpi, sourceDpi);
    }
    documentDpi = documentDpi > 0 ? documentDpi : PREVIEW_DPI;
    const dpi = Math.min(PREVIEW_DPI, documentDpi);
    const renderDpiByPageNumber = new Map<number, number>();
    for (const pageSize of pageSizes ?? []) {
        const sourceDpi = pageDpiByNumber.get(pageSize.pageNumber);
        const requestedDpi = Math.min(PREVIEW_DPI, sourceDpi ?? dpi);
        const renderDpi = resolvePagePreviewDpi(pageSize, requestedDpi);
        renderDpiByPageNumber.set(pageSize.pageNumber, renderDpi);
    }
    return {
        dpi,
        pageDpiByNumber,
        renderDpiByPageNumber,
    };
}

export const SCAN_CLEANUP_RASTER_MAX_PIXELS = 45_000_000;

export function resolveScanCleanupRasterRenderLimits(
    pageSize: IPdfPageSize | undefined,
    dpi: number,
    maxPixels = SCAN_CLEANUP_RASTER_MAX_PIXELS,
    crop?: {
        width: number;
        height: number;
    },
): IScanCleanupRasterRenderLimits {
    if (pageSize === undefined) {
        const scaleToFitPx = Math.max(1, Math.floor(Math.sqrt(maxPixels)));
        return {
            expectedWidthPx: scaleToFitPx,
            expectedHeightPx: scaleToFitPx,
            maxPixels,
            maxDimensionPx: SCAN_CLEANUP_MAX_DIMENSION_PX,
            scaleToFitPx,
        };
    }
    const physical = resolveScanCleanupPhysicalPageSize(pageSize);
    return {
        expectedWidthPx: crop?.width ?? Math.max(1, Math.ceil((physical.widthPoints * dpi) / 72)),
        expectedHeightPx: crop?.height ?? Math.max(1, Math.ceil((physical.heightPoints * dpi) / 72)),
        maxPixels,
        maxDimensionPx: SCAN_CLEANUP_MAX_DIMENSION_PX,
    };
}

/** The admitted pixel count of a page raster at physical `dpi`, capped by `maxPixels`. */
export function resolveScanCleanupPageRasterPixels(pageSize: IPdfPageSize, dpi: number, maxPixels: number) {
    const {expectedWidthPx, expectedHeightPx} = resolveScanCleanupRasterRenderLimits(pageSize, dpi, maxPixels);
    return Math.min(maxPixels, expectedWidthPx * expectedHeightPx);
}

/** Converts one browser page-ops raster use into a physical-DPI raster row. */
export function toPhysicalScanCleanupRasterRow(
    pageNumber: number,
    use: {
        kind: string;
        widthPx: number;
        heightPx: number;
        bitsPerComponent: number;
        objectNumber: number;
        xPpi: number;
        yPpi: number;
    },
    userUnit?: number,
): IScanCleanupRasterRow {
    return {
        pageNumber,
        type: use.kind,
        width: use.widthPx,
        height: use.heightPx,
        bitsPerComponent: use.bitsPerComponent,
        objectId: use.objectNumber,
        xPpi: scaleScanCleanupSourceDpiForUserUnit(use.xPpi, userUnit),
        yPpi: scaleScanCleanupSourceDpiForUserUnit(use.yPpi, userUnit),
    };
}

/**
 * Wraps a raw `pdfimages` page raster source so per-page and document DPIs are
 * divided by each page's `/UserUnit` using a sparse non-unit map.
 */
export function withPhysicalPageRasterSource(
    source: IScanCleanupPageRasterSource,
    userUnitByPage: ReadonlyMap<number, number>,
    options: {
        documentDpiOverride?: number | null | undefined;
        live?: boolean;
    } = {},
): IScanCleanupPageRasterSource {
    if (userUnitByPage.size === 0 && !options.live) {
        return source;
    }
    const hasOverride = options.documentDpiOverride !== undefined;
    const wrapped: IScanCleanupPageRasterSource = {
        get detected() {
            return source.detected;
        },
        get documentDpi() {
            return hasOverride ? options.documentDpiOverride : source.documentDpi;
        },
        get compactLayeredPageCount() {
            return source.compactLayeredPageCount;
        },
        get compactLayeredPageCountComplete() {
            return source.compactLayeredPageCountComplete;
        },
        async getPageRaster(pageNumber) {
            return scaleDetectedPageRasterForUserUnit(await source.getPageRaster(pageNumber), userUnitByPage.get(pageNumber));
        },
    };
    if (source.recordPageRaster !== undefined) {
        wrapped.recordPageRaster = (pageNumber, raster) => source.recordPageRaster?.(pageNumber, raster);
    }
    return wrapped;
}

export function invalidPdfPageNumbering(reason: string) {
    return new Error(`evb-pdf-page-ops returned invalid page numbering: ${reason}`);
}

/**
 * The geometry a page carries: the page view (CropBox intersected with
 * MediaBox) in PDF user space, plus the display rotation that view is presented
 * under. It is the same rectangle `split-pages` writes back and the same one
 * `pdftoppm -cropbox` rasterizes, so a canvas measured from it is the canvas the
 * assembled document ends up carrying.
 */
export function decodePdfPageSizeFinite(value: unknown) {
    return typeof value === 'number' && Number.isFinite(value) ? value : null;
}

/** The most page records one bounded page-size or detection read returns. */
export const PDF_PAGE_SIZE_STORE_MAX_READ_PAGES = 1_024;

export function toCropBoxPageSize(page: IPdfPageSize): IPdfPageSize {
    if (
        page.cropXPoints === undefined ||
        page.cropYPoints === undefined ||
        page.cropWidthPoints === undefined ||
        page.cropHeightPoints === undefined
    ) {
        return page;
    }
    return {
        ...page,
        xPoints: page.cropXPoints,
        yPoints: page.cropYPoints,
        widthPoints: page.cropWidthPoints,
        heightPoints: page.cropHeightPoints,
        renderBox: 'cropbox',
    };
}

function hasMediaGeometry(page: IPdfPageSize): page is IPdfPageSize & {
    mediaXPoints: number;
    mediaYPoints: number;
    mediaWidthPoints: number;
    mediaHeightPoints: number;
} {
    return (
        page.mediaXPoints !== undefined &&
        page.mediaYPoints !== undefined &&
        page.mediaWidthPoints !== undefined &&
        page.mediaHeightPoints !== undefined &&
        Number.isFinite(page.mediaXPoints) &&
        Number.isFinite(page.mediaYPoints) &&
        Number.isFinite(page.mediaWidthPoints) &&
        Number.isFinite(page.mediaHeightPoints) &&
        page.mediaWidthPoints > 0 &&
        page.mediaHeightPoints > 0
    );
}

export function toMediaBoxPageSize(page: IPdfPageSize): IPdfPageSize {
    if (!hasMediaGeometry(page)) {
        return page;
    }
    return {
        ...page,
        xPoints: page.mediaXPoints,
        yPoints: page.mediaYPoints,
        widthPoints: page.mediaWidthPoints,
        heightPoints: page.mediaHeightPoints,
        renderBox: 'mediabox',
    };
}

/**
 * A page view's wider MediaBox view, when the PDF declares one: the view the
 * engine may ask to analyze when the primary one seems to hide a spread, and
 * the facts that analysis is resolved from at the wider view's own plane.
 */
export function describeScanCleanupAlternateView(view: IPdfPageSize, facts: IScanCleanupManifestPageFacts) {
    const media = toMediaBoxPageSize(view);
    if (
        media.xPoints === view.xPoints &&
        media.yPoints === view.yPoints &&
        media.widthPoints === view.widthPoints &&
        media.heightPoints === view.heightPoints
    ) {
        return undefined;
    }
    const input: IScanCleanupAlternateViewInput = {
        primaryWidthPoints: view.widthPoints,
        primaryHeightPoints: view.heightPoints,
        widthPoints: media.widthPoints,
        heightPoints: media.heightPoints,
        page: {
            ...facts,
            dpi: resolveScanCleanupAnalysisDpi(media),
            facingPairGeometry: false,
        },
    };
    return {
        media,
        input,
    };
}

function decodeOptionalPdfBox(page: Record<string, unknown>, prefix: 'media' | 'crop') {
    const xPoints = decodePdfPageSizeFinite(page[`${prefix}XPoints`]);
    const yPoints = decodePdfPageSizeFinite(page[`${prefix}YPoints`]);
    const widthPoints = decodePdfPageSizeFinite(page[`${prefix}WidthPoints`]);
    const heightPoints = decodePdfPageSizeFinite(page[`${prefix}HeightPoints`]);
    if (xPoints === null || yPoints === null || widthPoints === null || heightPoints === null || widthPoints <= 0 || heightPoints <= 0) {
        return undefined;
    }
    return {
        [`${prefix}XPoints`]: xPoints,
        [`${prefix}YPoints`]: yPoints,
        [`${prefix}WidthPoints`]: widthPoints,
        [`${prefix}HeightPoints`]: heightPoints,
    } as const;
}

export function decodePdfPageSizeRecord(page: unknown, pageCount: number, recordLabel: string) {
    if (!isRecord(page)) {
        throw new Error(`evb-pdf-page-ops returned no geometry for ${recordLabel}`);
    }
    const widthPoints =
        decodePdfPageSizeFinite(page.widthPoints) ??
        (decodePdfPageSizeFinite(page.widthInches) === null ? null : decodePdfPageSizeFinite(page.widthInches)! * 72);
    const heightPoints =
        decodePdfPageSizeFinite(page.heightPoints) ??
        (decodePdfPageSizeFinite(page.heightInches) === null ? null : decodePdfPageSizeFinite(page.heightInches)! * 72);
    const pageNumber = decodePdfPageSizeFinite(page.pageNumber);
    if (pageNumber === null || !Number.isSafeInteger(pageNumber) || pageNumber < 1 || pageNumber > pageCount) {
        throw invalidPdfPageNumbering(`invalid page number for ${recordLabel}`);
    }
    if (widthPoints === null || heightPoints === null || widthPoints <= 0 || heightPoints <= 0) {
        throw new Error(`evb-pdf-page-ops returned invalid geometry for page ${String(pageNumber)}`);
    }
    const rawUserUnit = page.userUnit;
    let userUnit: number | undefined;
    if (rawUserUnit !== undefined) {
        const decodedUserUnit = decodePdfPageSizeFinite(rawUserUnit);
        if (decodedUserUnit === null || decodedUserUnit <= 0) {
            throw new Error(`evb-pdf-page-ops returned invalid UserUnit for page ${String(pageNumber)}`);
        }
        userUnit = decodedUserUnit;
    }
    const dominantImageWidthPx = decodePdfPageSizeFinite(page.dominantImageWidthPx);
    const dominantImageHeightPx = decodePdfPageSizeFinite(page.dominantImageHeightPx);
    const dominantImageWidthPoints = decodePdfPageSizeFinite(page.dominantImageWidthPoints);
    const dominantImageHeightPoints = decodePdfPageSizeFinite(page.dominantImageHeightPoints);
    const hasDominantImage =
        dominantImageWidthPx !== null &&
        dominantImageHeightPx !== null &&
        dominantImageWidthPoints !== null &&
        dominantImageHeightPoints !== null &&
        Number.isSafeInteger(dominantImageWidthPx) &&
        Number.isSafeInteger(dominantImageHeightPx) &&
        dominantImageWidthPx > 0 &&
        dominantImageHeightPx > 0 &&
        dominantImageWidthPoints > 0 &&
        dominantImageHeightPoints > 0;
    const media = decodeOptionalPdfBox(page, 'media');
    const crop = decodeOptionalPdfBox(page, 'crop');
    const renderBox = page.renderBox === 'cropbox' || page.renderBox === 'mediabox' ? page.renderBox : undefined;
    return {
        pageNumber,
        xPoints: decodePdfPageSizeFinite(page.xPoints) ?? 0,
        yPoints: decodePdfPageSizeFinite(page.yPoints) ?? 0,
        widthPoints,
        heightPoints,
        rotation: decodePdfPageSizeFinite(page.rotation) ?? 0,
        ...(userUnit === undefined ? {} : {userUnit}),
        ...(media ?? {}),
        ...(crop ?? {}),
        ...(renderBox === undefined ? {} : {renderBox}),
        ...(typeof page.allImagesPageAligned === 'boolean' ? {allImagesPageAligned: page.allImagesPageAligned} : {}),
        ...(hasDominantImage
            ? {
                  dominantImageWidthPx,
                  dominantImageHeightPx,
                  dominantImageWidthPoints,
                  dominantImageHeightPoints,
              }
            : {}),
    } satisfies IPdfPageSize;
}
