import {isRecord} from '@contracts/runtimeGuards';
import {
    detectPageRasterFromPageSize,
    detectSourceDpiFromPageSizes,
    normalizeScanCleanupUserUnit,
    scaleDetectedPageRasterForUserUnit,
    scaleScanCleanupSourceDpiForUserUnit,
    type IPdfPageSize,
    type IScanCleanupPageRasterSource,
    type IScanCleanupRasterBox,
    type IScanCleanupRasterRenderLimits,
    type IScanCleanupRasterRoi,
    type TScanCleanupQuarterRotation,
    type TScanCleanupRasterGrid,
} from '@evb/scan-cleanup/core/types';
import {PDF_RASTER_LIMIT_PRESETS} from '@contracts/pdfRasterJob';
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
// analysis grid. Preview bounds every decoded plane to the shared 4 MP preset.
export const SCAN_CLEANUP_PREVIEW_MAX_PIXELS = PDF_RASTER_LIMIT_PRESETS.scanCleanupBasePreview.maxPixels;
export const SCAN_CLEANUP_PREVIEW_MAX_DIMENSION_PX = PDF_RASTER_LIMIT_PRESETS.scanCleanupBasePreview.maxDimensionPx;

/**
 * Walks an integer preview DPI down from the closed-form square-root/edge
 * bound until the actual rounded host-raster grid fits within `maxPixels` and
 * `maxDimensionPx`, including rotated or non-unit UserUnit pages.
 */
export function clampScanCleanupPreviewDpi(
    pageSize: IPdfPageSize | undefined,
    requestedDpi: number,
    maxPixels: number = SCAN_CLEANUP_PREVIEW_MAX_PIXELS,
    maxDimensionPx: number = SCAN_CLEANUP_PREVIEW_MAX_DIMENSION_PX,
) {
    if (!Number.isFinite(requestedDpi) || requestedDpi <= 0) {
        return 1;
    }
    const clampedMaxPixels = Math.max(1, Math.floor(maxPixels));
    const clampedMaxDim = Math.max(1, Math.min(Math.floor(maxDimensionPx), SCAN_CLEANUP_MAX_DIMENSION_PX));
    let dpi = Math.max(1, Math.floor(requestedDpi));
    if (pageSize === undefined) {
        return dpi;
    }
    const physical = resolveScanCleanupPhysicalPageSize(pageSize);
    const pageAreaPoints = physical.widthPoints * physical.heightPoints;
    if (!Number.isFinite(pageAreaPoints) || pageAreaPoints <= 0) {
        return dpi;
    }
    const maxEdgePoints = Math.max(physical.widthPoints, physical.heightPoints);
    dpi = Math.max(
        1,
        Math.min(dpi, Math.floor(72 * Math.sqrt(clampedMaxPixels / pageAreaPoints)), Math.floor((72 * clampedMaxDim) / maxEdgePoints)),
    );
    for (;;) {
        const plan = resolveScanCleanupHostPageGeometry(pageSize, dpi);
        if (
            dpi === 1 ||
            (plan.expectedWidthPx <= clampedMaxDim &&
                plan.expectedHeightPx <= clampedMaxDim &&
                plan.expectedWidthPx * plan.expectedHeightPx <= clampedMaxPixels)
        ) {
            return dpi;
        }
        dpi -= 1;
    }
}

/**
 * Canonical analysis DPI for interactive preview: identical to
 * `resolveScanCleanupAnalysisDpi` except bounded by the 4 MP preview preset
 * so preview analysis never allocates beyond the renderer preview budget.
 */
export function resolveScanCleanupPreviewAnalysisDpi(
    pageSize: IPdfPageSize | undefined,
    maxPixels: number = SCAN_CLEANUP_PREVIEW_MAX_PIXELS,
) {
    const analysisDpi = resolveScanCleanupAnalysisDpi(pageSize);
    return clampScanCleanupPreviewDpi(pageSize, analysisDpi, maxPixels);
}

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
    pageSize,
    maxPixels = SCAN_CLEANUP_PREVIEW_MAX_PIXELS,
}: {
    displayDpi: number;
    outputMode: 'bw' | 'color' | 'grayscale' | 'mixed' | undefined;
    sourceDpi: number;
    pageSize?: IPdfPageSize | undefined;
    maxPixels?: number | undefined;
}) {
    const binaryCapable = outputMode === undefined || outputMode === 'bw' || outputMode === 'mixed';
    if (!binaryCapable) {
        return pageSize === undefined ? displayDpi : clampScanCleanupPreviewDpi(pageSize, displayDpi, maxPixels);
    }
    const desiredDpi = Math.max(displayDpi, Math.floor(Math.min(sourceDpi, displayDpi * 2)));
    return pageSize === undefined ? desiredDpi : clampScanCleanupPreviewDpi(pageSize, desiredDpi, maxPixels);
}

export function resolvePagePreviewDpi(pageSize: IPdfPageSize, requestedDpi: number, maxPixels: number = SCAN_CLEANUP_PREVIEW_MAX_PIXELS) {
    const physical = resolveScanCleanupPhysicalPageSize(pageSize);
    const pageAreaPoints = physical.widthPoints * physical.heightPoints;
    if (!Number.isFinite(pageAreaPoints) || pageAreaPoints <= 0) {
        return requestedDpi;
    }
    return clampScanCleanupPreviewDpi(pageSize, requestedDpi, maxPixels);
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
    const wrapped = Object.create(source) as IScanCleanupPageRasterSource;
    if (options.documentDpiOverride !== undefined) {
        Object.defineProperty(wrapped, 'documentDpi', {
            configurable: true,
            enumerable: true,
            value: options.documentDpiOverride,
        });
    }
    wrapped.getPageRaster = async (pageNumber) =>
        scaleDetectedPageRasterForUserUnit(await source.getPageRaster(pageNumber), userUnitByPage.get(pageNumber));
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
    const rawPopplerRotation = page.popplerRotation;
    let popplerRotation: 0 | 90 | 180 | 270 | null | undefined;
    if (rawPopplerRotation === null) {
        popplerRotation = null;
    } else if (rawPopplerRotation !== undefined) {
        const decodedPopplerRotation = decodePdfPageSizeFinite(rawPopplerRotation);
        if (
            decodedPopplerRotation !== 0 &&
            decodedPopplerRotation !== 90 &&
            decodedPopplerRotation !== 180 &&
            decodedPopplerRotation !== 270
        ) {
            throw new Error(`evb-pdf-page-ops returned invalid popplerRotation for page ${String(pageNumber)}`);
        }
        popplerRotation = decodedPopplerRotation;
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
        ...(popplerRotation === undefined ? {} : {popplerRotation}),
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

const HOST_BOX_EQUALITY_EPSILON = 1e-4;
const HOST_INTEGER_PIXEL_OFFSET_EPSILON = 1e-3;

function normalizeHostQuarterRotation(rotation: number): TScanCleanupQuarterRotation {
    if (!Number.isFinite(rotation)) {
        return 0;
    }
    return ((((Math.round(rotation / 90) % 4) + 4) % 4) * 90) as TScanCleanupQuarterRotation;
}

function hostBoxesEqual(ax0: number, ay0: number, ax1: number, ay1: number, bx0: number, by0: number, bx1: number, by1: number): boolean {
    return (
        Math.abs(ax0 - bx0) <= HOST_BOX_EQUALITY_EPSILON &&
        Math.abs(ay0 - by0) <= HOST_BOX_EQUALITY_EPSILON &&
        Math.abs(ax1 - bx1) <= HOST_BOX_EQUALITY_EPSILON &&
        Math.abs(ay1 - by1) <= HOST_BOX_EQUALITY_EPSILON
    );
}

function hasHostMediaBox(page: IPdfPageSize): page is IPdfPageSize & {
    mediaXPoints: number;
    mediaYPoints: number;
    mediaWidthPoints: number;
    mediaHeightPoints: number;
} {
    return (
        typeof page.mediaXPoints === 'number' &&
        typeof page.mediaYPoints === 'number' &&
        typeof page.mediaWidthPoints === 'number' &&
        typeof page.mediaHeightPoints === 'number' &&
        Number.isFinite(page.mediaXPoints) &&
        Number.isFinite(page.mediaYPoints) &&
        Number.isFinite(page.mediaWidthPoints) &&
        Number.isFinite(page.mediaHeightPoints) &&
        page.mediaWidthPoints > 0 &&
        page.mediaHeightPoints > 0
    );
}

function hasHostCropBox(page: IPdfPageSize): page is IPdfPageSize & {
    cropXPoints: number;
    cropYPoints: number;
    cropWidthPoints: number;
    cropHeightPoints: number;
} {
    return (
        typeof page.cropXPoints === 'number' &&
        typeof page.cropYPoints === 'number' &&
        typeof page.cropWidthPoints === 'number' &&
        typeof page.cropHeightPoints === 'number' &&
        Number.isFinite(page.cropXPoints) &&
        Number.isFinite(page.cropYPoints) &&
        Number.isFinite(page.cropWidthPoints) &&
        Number.isFinite(page.cropHeightPoints) &&
        page.cropWidthPoints > 0 &&
        page.cropHeightPoints > 0
    );
}

export interface IScanCleanupHostPageGeometryPlan {
    readonly grid: TScanCleanupRasterGrid;
    readonly renderBox: 'cropbox' | 'mediabox';
    readonly box: IScanCleanupRasterBox;
    readonly fullGridWidthPx: number;
    readonly fullGridHeightPx: number;
    readonly expectedWidthPx: number;
    readonly expectedHeightPx: number;
    readonly rotation: TScanCleanupQuarterRotation;
    readonly userUnit: number;
    readonly physicalDpi: number;
    /**
     * True when the requested box extends outside `CropBox ∩ MediaBox`, so
     * PDF.js requires a private `createPdfDerivedView({kind: 'remove-crop'})`
     * view to expose off-crop MediaBox pixels.
     */
    readonly offCropMediaBox: boolean;
    /** Derived integer top-left region on the MediaBox grid when `grid === 'mediabox-slice'`. */
    readonly slice?: IScanCleanupRasterRoi | undefined;
}

/**
 * Resolves explicit host-raster geometry from page-ops page geometry and
 * canonical physical DPI (never multiplying DPI by UserUnit).
 */
export function resolveScanCleanupHostPageGeometry(
    page: IPdfPageSize,
    physicalDpi: number,
    requestedRenderBox?: 'cropbox' | 'mediabox',
): IScanCleanupHostPageGeometryPlan {
    if (!Number.isFinite(physicalDpi) || physicalDpi <= 0) {
        throw new RangeError(`Scan cleanup physical DPI must be finite and positive (got ${String(physicalDpi)})`);
    }
    const rotation = normalizeHostQuarterRotation(page.rotation);
    const physical = resolveScanCleanupPhysicalPageSize({
        widthPoints: page.widthPoints,
        heightPoints: page.heightPoints,
        rotation,
        ...(page.userUnit !== undefined ? {userUnit: page.userUnit} : {}),
    });
    const userUnit = physical.userUnit;
    const effectiveRenderBox = requestedRenderBox ?? (page.renderBox === 'mediabox' ? 'mediabox' : 'cropbox');

    const toDimensions = (widthPoints: number, heightPoints: number) => {
        const size = resolveScanCleanupPhysicalPageSize({widthPoints, heightPoints, rotation, userUnit});
        return {
            widthPx: Math.max(1, Math.ceil((size.widthPoints * physicalDpi) / 72)),
            heightPx: Math.max(1, Math.ceil((size.heightPoints * physicalDpi) / 72)),
        };
    };

    if (effectiveRenderBox === 'mediabox') {
        const mediaBox: IScanCleanupRasterBox = hasHostMediaBox(page)
            ? {
                  xPoints: page.mediaXPoints,
                  yPoints: page.mediaYPoints,
                  widthPoints: page.mediaWidthPoints,
                  heightPoints: page.mediaHeightPoints,
              }
            : {
                  xPoints: page.xPoints,
                  yPoints: page.yPoints,
                  widthPoints: page.widthPoints,
                  heightPoints: page.heightPoints,
              };
        const mx0 = mediaBox.xPoints;
        const my0 = mediaBox.yPoints;
        const mx1 = mx0 + mediaBox.widthPoints;
        const my1 = my0 + mediaBox.heightPoints;
        const declaredCrop = hasHostCropBox(page)
            ? {
                  x0: page.cropXPoints,
                  y0: page.cropYPoints,
                  x1: page.cropXPoints + page.cropWidthPoints,
                  y1: page.cropYPoints + page.cropHeightPoints,
              }
            : {
                  x0: page.xPoints,
                  y0: page.yPoints,
                  x1: page.xPoints + page.widthPoints,
                  y1: page.yPoints + page.heightPoints,
              };
        const cropInterX0 = Math.max(mx0, declaredCrop.x0);
        const cropInterY0 = Math.max(my0, declaredCrop.y0);
        const cropInterX1 = Math.min(mx1, declaredCrop.x1);
        const cropInterY1 = Math.min(my1, declaredCrop.y1);
        const hasValidSmallerCrop =
            cropInterX1 > cropInterX0 + HOST_BOX_EQUALITY_EPSILON &&
            cropInterY1 > cropInterY0 + HOST_BOX_EQUALITY_EPSILON &&
            !hostBoxesEqual(cropInterX0, cropInterY0, cropInterX1, cropInterY1, mx0, my0, mx1, my1);
        const dims = toDimensions(mediaBox.widthPoints, mediaBox.heightPoints);
        return {
            grid: 'mediabox',
            renderBox: 'mediabox',
            box: mediaBox,
            fullGridWidthPx: dims.widthPx,
            fullGridHeightPx: dims.heightPx,
            expectedWidthPx: dims.widthPx,
            expectedHeightPx: dims.heightPx,
            rotation,
            userUnit,
            physicalDpi,
            offCropMediaBox: hasValidSmallerCrop,
        };
    }

    if (!hasHostMediaBox(page)) {
        const cropBox: IScanCleanupRasterBox = {
            xPoints: page.xPoints,
            yPoints: page.yPoints,
            widthPoints: page.widthPoints,
            heightPoints: page.heightPoints,
        };
        const dims = toDimensions(cropBox.widthPoints, cropBox.heightPoints);
        return {
            grid: 'cropbox',
            renderBox: 'cropbox',
            box: cropBox,
            fullGridWidthPx: dims.widthPx,
            fullGridHeightPx: dims.heightPx,
            expectedWidthPx: dims.widthPx,
            expectedHeightPx: dims.heightPx,
            rotation,
            userUnit,
            physicalDpi,
            offCropMediaBox: false,
        };
    }

    const mx0 = page.mediaXPoints;
    const my0 = page.mediaYPoints;
    const mx1 = mx0 + page.mediaWidthPoints;
    const my1 = my0 + page.mediaHeightPoints;
    const rawCx0 = page.xPoints;
    const rawCy0 = page.yPoints;
    const rawCx1 = rawCx0 + page.widthPoints;
    const rawCy1 = rawCy0 + page.heightPoints;
    const cx0 = Math.max(mx0, rawCx0);
    const cy0 = Math.max(my0, rawCy0);
    const cx1 = Math.min(mx1, rawCx1);
    const cy1 = Math.min(my1, rawCy1);
    const mediaBox: IScanCleanupRasterBox = {
        xPoints: mx0,
        yPoints: my0,
        widthPoints: page.mediaWidthPoints,
        heightPoints: page.mediaHeightPoints,
    };
    const mediaDims = toDimensions(mediaBox.widthPoints, mediaBox.heightPoints);

    if (
        cx1 <= cx0 + HOST_BOX_EQUALITY_EPSILON ||
        cy1 <= cy0 + HOST_BOX_EQUALITY_EPSILON ||
        hostBoxesEqual(cx0, cy0, cx1, cy1, mx0, my0, mx1, my1)
    ) {
        return {
            grid: 'mediabox',
            renderBox: 'mediabox',
            box: mediaBox,
            fullGridWidthPx: mediaDims.widthPx,
            fullGridHeightPx: mediaDims.heightPx,
            expectedWidthPx: mediaDims.widthPx,
            expectedHeightPx: mediaDims.heightPx,
            rotation,
            userUnit,
            physicalDpi,
            offCropMediaBox: false,
        };
    }

    let offsetXRaw: number;
    let offsetYRaw: number;
    switch (rotation) {
        case 0:
            offsetXRaw = cx0 - mx0;
            offsetYRaw = my1 - cy1;
            break;
        case 90:
            offsetXRaw = cy0 - my0;
            offsetYRaw = cx0 - mx0;
            break;
        case 180:
            offsetXRaw = mx1 - cx1;
            offsetYRaw = cy0 - my0;
            break;
        case 270:
            offsetXRaw = my1 - cy1;
            offsetYRaw = mx1 - cx1;
            break;
    }

    const effectiveBox: IScanCleanupRasterBox = {
        xPoints: cx0,
        yPoints: cy0,
        widthPoints: cx1 - cx0,
        heightPoints: cy1 - cy0,
    };
    const effectiveDims = toDimensions(effectiveBox.widthPoints, effectiveBox.heightPoints);
    const swapsAxes = rotation === 90 || rotation === 270;
    const effectiveRawWidth = swapsAxes ? cy1 - cy0 : cx1 - cx0;
    const effectiveRawHeight = swapsAxes ? cx1 - cx0 : cy1 - cy0;
    const scale = (physicalDpi * userUnit) / 72;
    const exactX = offsetXRaw * scale;
    const exactY = offsetYRaw * scale;
    const exactEndX = (offsetXRaw + effectiveRawWidth) * scale;
    const exactEndY = (offsetYRaw + effectiveRawHeight) * scale;
    const roundedX = Math.max(0, Math.round(exactX));
    const roundedY = Math.max(0, Math.round(exactY));
    const roundedEndX = Math.max(0, Math.round(exactEndX));
    const roundedEndY = Math.max(0, Math.round(exactEndY));
    const isIntegerX = Math.abs(exactX - roundedX) <= HOST_INTEGER_PIXEL_OFFSET_EPSILON;
    const isIntegerY = Math.abs(exactY - roundedY) <= HOST_INTEGER_PIXEL_OFFSET_EPSILON;
    const isIntegerEndX = Math.abs(exactEndX - roundedEndX) <= HOST_INTEGER_PIXEL_OFFSET_EPSILON;
    const isIntegerEndY = Math.abs(exactEndY - roundedEndY) <= HOST_INTEGER_PIXEL_OFFSET_EPSILON;
    const isExactIntegerSlice = isIntegerX && isIntegerY && isIntegerEndX && isIntegerEndY;
    const strictlyInsideMediaBox =
        cx0 > mx0 + HOST_BOX_EQUALITY_EPSILON &&
        cy0 > my0 + HOST_BOX_EQUALITY_EPSILON &&
        cx1 < mx1 - HOST_BOX_EQUALITY_EPSILON &&
        cy1 < my1 - HOST_BOX_EQUALITY_EPSILON;

    if (!isExactIntegerSlice && strictlyInsideMediaBox) {
        return {
            grid: 'cropbox',
            renderBox: 'cropbox',
            box: effectiveBox,
            fullGridWidthPx: effectiveDims.widthPx,
            fullGridHeightPx: effectiveDims.heightPx,
            expectedWidthPx: effectiveDims.widthPx,
            expectedHeightPx: effectiveDims.heightPx,
            rotation,
            userUnit,
            physicalDpi,
            offCropMediaBox: false,
        };
    }

    const x = Math.min(
        Math.max(0, mediaDims.widthPx - 1),
        isIntegerX ? roundedX : Math.max(0, Math.ceil(exactX - HOST_INTEGER_PIXEL_OFFSET_EPSILON)),
    );
    const y = Math.min(
        Math.max(0, mediaDims.heightPx - 1),
        isIntegerY ? roundedY : Math.max(0, Math.ceil(exactY - HOST_INTEGER_PIXEL_OFFSET_EPSILON)),
    );
    const endX = Math.min(mediaDims.widthPx, isIntegerEndX ? roundedEndX : Math.floor(exactEndX + HOST_INTEGER_PIXEL_OFFSET_EPSILON));
    const endY = Math.min(mediaDims.heightPx, isIntegerEndY ? roundedEndY : Math.floor(exactEndY + HOST_INTEGER_PIXEL_OFFSET_EPSILON));
    const slice: IScanCleanupRasterRoi = {
        x,
        y,
        width: Math.max(1, Math.min(effectiveDims.widthPx, endX - x, mediaDims.widthPx - x)),
        height: Math.max(1, Math.min(effectiveDims.heightPx, endY - y, mediaDims.heightPx - y)),
    };
    return {
        grid: 'mediabox-slice',
        renderBox: 'cropbox',
        box: mediaBox,
        fullGridWidthPx: mediaDims.widthPx,
        fullGridHeightPx: mediaDims.heightPx,
        expectedWidthPx: slice.width,
        expectedHeightPx: slice.height,
        rotation,
        userUnit,
        physicalDpi,
        offCropMediaBox: false,
        slice,
    };
}

/**
 * Validates and composes a top-left integer device ROI onto an explicit host
 * geometry plan, adding a detail offset at most once and verifying all four
 * edges against the base view and full grid before handing off.
 */
export function composeScanCleanupHostRasterRoi(
    plan: IScanCleanupHostPageGeometryPlan,
    detailRoi: IScanCleanupRasterRoi | undefined,
): {
    region: IScanCleanupRasterRoi | undefined;
    expectedWidthPx: number;
    expectedHeightPx: number;
} {
    if (detailRoi === undefined) {
        return {
            region: plan.slice,
            expectedWidthPx: plan.expectedWidthPx,
            expectedHeightPx: plan.expectedHeightPx,
        };
    }
    for (const [field, value, min] of [
        ['x', detailRoi.x, 0],
        ['y', detailRoi.y, 0],
        ['width', detailRoi.width, 1],
        ['height', detailRoi.height, 1],
    ] as const) {
        if (!Number.isSafeInteger(value) || value < min) {
            throw new RangeError(`Scan cleanup raster ROI ${field} must be a safe integer >= ${String(min)} (got ${String(value)})`);
        }
    }
    const baseOffsetX = plan.slice?.x ?? 0;
    const baseOffsetY = plan.slice?.y ?? 0;
    const baseWidthPx = plan.expectedWidthPx;
    const baseHeightPx = plan.expectedHeightPx;
    if (detailRoi.x + detailRoi.width > baseWidthPx || detailRoi.y + detailRoi.height > baseHeightPx) {
        throw new RangeError(
            `Scan cleanup raster ROI (${String(detailRoi.x)},${String(detailRoi.y)} ${String(detailRoi.width)}x${String(detailRoi.height)}) exceeds page extent ${String(baseWidthPx)}x${String(baseHeightPx)}`,
        );
    }
    const region: IScanCleanupRasterRoi = {
        x: baseOffsetX + detailRoi.x,
        y: baseOffsetY + detailRoi.y,
        width: detailRoi.width,
        height: detailRoi.height,
    };
    if (
        region.x < 0 ||
        region.y < 0 ||
        region.x + region.width > plan.fullGridWidthPx ||
        region.y + region.height > plan.fullGridHeightPx
    ) {
        throw new RangeError(
            `Composed scan cleanup raster ROI (${String(region.x)},${String(region.y)} ${String(region.width)}x${String(region.height)}) exceeds full grid ${String(plan.fullGridWidthPx)}x${String(plan.fullGridHeightPx)}`,
        );
    }
    return {
        region,
        expectedWidthPx: region.width,
        expectedHeightPx: region.height,
    };
}
