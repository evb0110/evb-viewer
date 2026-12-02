import {PDF_POINTS_PER_INCH} from '@pdf-core/imageExportResolution';

const BOX_EQUALITY_EPSILON = 1e-4;
const INTEGER_PIXEL_OFFSET_EPSILON = 1e-3;
const DPI_INTEGER_SNAP_EPSILON = 1e-9;
const PDFINFO_PAGE_ROTATION_RE = /^Page(?:\s+(\d+))?\s+rot:\s+(-?\d+)\s*$/u;

export type TPdfPageQuarterRotation = 0 | 90 | 180 | 270;

export interface IPdfPageBoxGeometry {
    xPoints: number;
    yPoints: number;
    widthPoints: number;
    heightPoints: number;
    rotation?: number | undefined;
    userUnit?: number | undefined;
    mediaXPoints?: number | undefined;
    mediaYPoints?: number | undefined;
    mediaWidthPoints?: number | undefined;
    mediaHeightPoints?: number | undefined;
    cropXPoints?: number | undefined;
    cropYPoints?: number | undefined;
    cropWidthPoints?: number | undefined;
    cropHeightPoints?: number | undefined;
    renderBox?: 'cropbox' | 'mediabox' | undefined;
}

export interface IPdfPhysicalPageSize {
    widthPts: number;
    heightPts: number;
    widthInches: number;
    heightInches: number;
    rotation: TPdfPageQuarterRotation;
    userUnit: number;
    swapsAxes: boolean;
}

export interface IPdfRasterDimensions {
    widthPx: number;
    heightPx: number;
    widthPts: number;
    heightPts: number;
    popplerDpi: number;
    userUnit: number;
    rotation: TPdfPageQuarterRotation;
}

export interface IPopplerPixelSlice {
    x: number;
    y: number;
    width: number;
    height: number;
}

export interface IPdfRawCropMargins {
    top: number;
    bottom: number;
    left: number;
    right: number;
}

export type TPopplerPageRenderKind = 'mediabox' | 'cropbox' | 'media-slice' | 'fractional-crop';

export interface IPopplerPageRenderPlan {
    kind: TPopplerPageRenderKind;
    physicalDpi: number;
    popplerDpi: number;
    widthPx: number;
    heightPx: number;
    widthPts: number;
    heightPts: number;
    userUnit: number;
    rotation: TPdfPageQuarterRotation;
    slice?: IPopplerPixelSlice;
    fallbackSlice?: IPopplerPixelSlice;
    cropMargins?: IPdfRawCropMargins;
}

export interface IPopplerBatchablePage<TPage = unknown> {
    pageNumber: number;
    batchKey: string;
    page: TPage;
}

export interface IPopplerRotationMismatch {
    pageNumber: number;
    expectedRotation: TPdfPageQuarterRotation;
    popplerRotation: TPdfPageQuarterRotation;
}

export function normalizePdfPageRotation(rotation = 0): TPdfPageQuarterRotation {
    if (!Number.isFinite(rotation)) {
        return 0;
    }
    return ((((Math.round(rotation / 90) % 4) + 4) % 4) * 90) as TPdfPageQuarterRotation;
}

export function normalizePdfUserUnit(userUnit?: number): number {
    return typeof userUnit === 'number' && Number.isFinite(userUnit) && userUnit > 0 ? userUnit : 1;
}

/**
 * Effective Poppler `-r` argument for a physical target DPI. Poppler ignores
 * `/UserUnit`, so multiplying by `userUnit` restores the physical pixel grid.
 */
export function scalePdfDpiForPoppler(physicalDpi: number, userUnit?: number): number {
    const scaled = physicalDpi * normalizePdfUserUnit(userUnit);
    const rounded = Math.round(scaled);
    return Math.abs(scaled - rounded) <= DPI_INTEGER_SNAP_EPSILON ? rounded : scaled;
}

/**
 * Converts a source image DPI reported in default user-space units (`pdfimages`,
 * PDF.js operator-list CTM, or native dominant-image points) into physical DPI.
 */
export function scalePdfSourceDpiForUserUnit(rawDpi: number, userUnit?: number): number {
    if (!Number.isFinite(rawDpi) || rawDpi <= 0) {
        return rawDpi;
    }
    const unit = normalizePdfUserUnit(userUnit);
    return unit === 1 ? rawDpi : Math.max(1, Math.round(rawDpi / unit));
}

export function resolvePdfPhysicalPageSize(
    page: Pick<IPdfPageBoxGeometry, 'widthPoints' | 'heightPoints' | 'rotation' | 'userUnit'>,
): IPdfPhysicalPageSize {
    const rotation = normalizePdfPageRotation(page.rotation);
    const userUnit = normalizePdfUserUnit(page.userUnit);
    const swapsAxes = rotation === 90 || rotation === 270;
    const widthPts = (swapsAxes ? page.heightPoints : page.widthPoints) * userUnit;
    const heightPts = (swapsAxes ? page.widthPoints : page.heightPoints) * userUnit;
    return {
        widthPts,
        heightPts,
        widthInches: widthPts / PDF_POINTS_PER_INCH,
        heightInches: heightPts / PDF_POINTS_PER_INCH,
        rotation,
        userUnit,
        swapsAxes,
    };
}

export function resolvePdfRasterDimensions(
    page: Pick<IPdfPageBoxGeometry, 'widthPoints' | 'heightPoints' | 'rotation' | 'userUnit'>,
    physicalDpi: number,
): IPdfRasterDimensions {
    const physical = resolvePdfPhysicalPageSize(page);
    return {
        widthPx: Math.max(1, Math.ceil((physical.widthPts * physicalDpi) / PDF_POINTS_PER_INCH)),
        heightPx: Math.max(1, Math.ceil((physical.heightPts * physicalDpi) / PDF_POINTS_PER_INCH)),
        widthPts: physical.widthPts,
        heightPts: physical.heightPts,
        popplerDpi: scalePdfDpiForPoppler(physicalDpi, physical.userUnit),
        userUnit: physical.userUnit,
        rotation: physical.rotation,
    };
}

function hasMediaBox(page: IPdfPageBoxGeometry): page is IPdfPageBoxGeometry & {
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

function boxesEqual(ax0: number, ay0: number, ax1: number, ay1: number, bx0: number, by0: number, bx1: number, by1: number): boolean {
    return (
        Math.abs(ax0 - bx0) <= BOX_EQUALITY_EPSILON &&
        Math.abs(ay0 - by0) <= BOX_EQUALITY_EPSILON &&
        Math.abs(ax1 - bx1) <= BOX_EQUALITY_EPSILON &&
        Math.abs(ay1 - by1) <= BOX_EQUALITY_EPSILON
    );
}

/**
 * Computes the canonical Poppler render plan from native `page-sizes` geometry.
 *
 * - Whole-media views (including disjoint CropBoxes where native fell back to
 *   MediaBox) render from MediaBox with no `-cropbox` and no slice flags.
 * - Partial views whose rotated MediaBox pixel offset lands on the integer grid
 *   render from MediaBox with `-x -y -W -H` (never combined with `-cropbox`).
 * - Partial views with fractional rotated pixel offsets report raw MediaBox
 *   margins so callers can stage a contained CropBox in scratch PDF and render
 *   whole `-cropbox` with exact subpixel sampling phase, plus a bounded integer
 *   `fallbackSlice` when staging is unavailable.
 */
export function resolvePopplerPageRenderPlan(page: IPdfPageBoxGeometry, physicalDpi: number): IPopplerPageRenderPlan {
    const physical = resolvePdfPhysicalPageSize(page);
    const popplerDpi = scalePdfDpiForPoppler(physicalDpi, physical.userUnit);
    const widthPx = Math.max(1, Math.ceil((physical.widthPts * physicalDpi) / PDF_POINTS_PER_INCH));
    const heightPx = Math.max(1, Math.ceil((physical.heightPts * physicalDpi) / PDF_POINTS_PER_INCH));
    const base = {
        physicalDpi,
        popplerDpi,
        widthPx,
        heightPx,
        widthPts: physical.widthPts,
        heightPts: physical.heightPts,
        userUnit: physical.userUnit,
        rotation: physical.rotation,
    };

    if (page.renderBox === 'mediabox') {
        return {
            ...base,
            kind: 'mediabox',
        };
    }

    if (!hasMediaBox(page)) {
        return {
            ...base,
            kind: 'cropbox',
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
    const clampedCx0 = Math.max(mx0, rawCx0);
    const clampedCy0 = Math.max(my0, rawCy0);
    const clampedCx1 = Math.min(mx1, rawCx1);
    const clampedCy1 = Math.min(my1, rawCy1);

    if (clampedCx1 <= clampedCx0 + BOX_EQUALITY_EPSILON || clampedCy1 <= clampedCy0 + BOX_EQUALITY_EPSILON) {
        const mediaPhysical = resolvePdfPhysicalPageSize({
            widthPoints: page.mediaWidthPoints,
            heightPoints: page.mediaHeightPoints,
            rotation: physical.rotation,
            userUnit: physical.userUnit,
        });
        return {
            ...base,
            widthPts: mediaPhysical.widthPts,
            heightPts: mediaPhysical.heightPts,
            widthPx: Math.max(1, Math.ceil((mediaPhysical.widthPts * physicalDpi) / PDF_POINTS_PER_INCH)),
            heightPx: Math.max(1, Math.ceil((mediaPhysical.heightPts * physicalDpi) / PDF_POINTS_PER_INCH)),
            kind: 'mediabox',
        };
    }

    const cx0 = clampedCx0;
    const cy0 = clampedCy0;
    const cx1 = clampedCx1;
    const cy1 = clampedCy1;
    const effectivePhysical = resolvePdfPhysicalPageSize({
        widthPoints: cx1 - cx0,
        heightPoints: cy1 - cy0,
        rotation: physical.rotation,
        userUnit: physical.userUnit,
    });
    const effectiveWidthPx = Math.max(1, Math.ceil((effectivePhysical.widthPts * physicalDpi) / PDF_POINTS_PER_INCH));
    const effectiveHeightPx = Math.max(1, Math.ceil((effectivePhysical.heightPts * physicalDpi) / PDF_POINTS_PER_INCH));
    const effectiveBase = {
        ...base,
        widthPts: effectivePhysical.widthPts,
        heightPts: effectivePhysical.heightPts,
        widthPx: effectiveWidthPx,
        heightPx: effectiveHeightPx,
    };

    if (boxesEqual(cx0, cy0, cx1, cy1, mx0, my0, mx1, my1)) {
        return {
            ...effectiveBase,
            kind: 'mediabox',
        };
    }

    let offsetXRaw: number;
    let offsetYRaw: number;
    switch (physical.rotation) {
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

    const scale = popplerDpi / PDF_POINTS_PER_INCH;
    const exactX = offsetXRaw * scale;
    const exactY = offsetYRaw * scale;
    const mediaWidthPx = Math.max(
        1,
        Math.ceil(((physical.swapsAxes ? page.mediaHeightPoints : page.mediaWidthPoints) * popplerDpi) / PDF_POINTS_PER_INCH),
    );
    const mediaHeightPx = Math.max(
        1,
        Math.ceil(((physical.swapsAxes ? page.mediaWidthPoints : page.mediaHeightPoints) * popplerDpi) / PDF_POINTS_PER_INCH),
    );

    const cropMargins: IPdfRawCropMargins = {
        left: Math.max(0, cx0 - mx0),
        bottom: Math.max(0, cy0 - my0),
        right: Math.max(0, mx1 - cx1),
        top: Math.max(0, my1 - cy1),
    };

    const roundedX = Math.max(0, Math.round(exactX));
    const roundedY = Math.max(0, Math.round(exactY));
    const isIntegerOffset =
        Math.abs(exactX - roundedX) <= INTEGER_PIXEL_OFFSET_EPSILON && Math.abs(exactY - roundedY) <= INTEGER_PIXEL_OFFSET_EPSILON;

    if (isIntegerOffset) {
        return {
            ...effectiveBase,
            kind: 'media-slice',
            slice: {
                x: roundedX,
                y: roundedY,
                width: Math.min(effectiveWidthPx, Math.max(1, mediaWidthPx - roundedX)),
                height: Math.min(effectiveHeightPx, Math.max(1, mediaHeightPx - roundedY)),
            },
            cropMargins,
        };
    }

    const flooredX = Math.max(0, Math.floor(exactX));
    const flooredY = Math.max(0, Math.floor(exactY));
    return {
        ...effectiveBase,
        kind: 'fractional-crop',
        cropMargins,
        fallbackSlice: {
            x: flooredX,
            y: flooredY,
            width: Math.min(effectiveWidthPx, Math.max(1, mediaWidthPx - flooredX)),
            height: Math.min(effectiveHeightPx, Math.max(1, mediaHeightPx - flooredY)),
        },
    };
}

/**
 * Formats the box, DPI, and optional slice switches for `pdftoppm`.
 * Never combines `-x -y -W -H` with `-cropbox`.
 */
export function buildPopplerPageRenderArgs(
    plan: IPopplerPageRenderPlan,
    options: {
        useStagedCropBox?: boolean;
    } = {},
): string[] {
    if (plan.kind === 'cropbox' || (plan.kind === 'fractional-crop' && options.useStagedCropBox)) {
        return ['-cropbox', '-r', String(plan.popplerDpi)];
    }
    if (plan.kind === 'mediabox') {
        return ['-r', String(plan.popplerDpi)];
    }
    const slice = plan.kind === 'media-slice' ? plan.slice! : plan.fallbackSlice!;
    return [
        '-r',
        String(plan.popplerDpi),
        '-x',
        String(slice.x),
        '-y',
        String(slice.y),
        '-W',
        String(slice.width),
        '-H',
        String(slice.height),
    ];
}

export function buildCanonicalCropSaveMutationsPayload(
    pages: ReadonlyArray<{
        pageNumber: number;
        cropMargins: IPdfRawCropMargins;
    }>,
) {
    return {
        pageCrops: pages.map(({pageNumber, cropMargins}) => ({
            pageIndex: pageNumber - 1,
            top: cropMargins.top,
            bottom: cropMargins.bottom,
            left: cropMargins.left,
            right: cropMargins.right,
        })),
    };
}

export function groupConsecutivePopplerRenderPlans<TPage>(
    items: readonly IPopplerBatchablePage<TPage>[],
    maxBatchPages = Number.POSITIVE_INFINITY,
): Array<Array<IPopplerBatchablePage<TPage>>> {
    const groups: Array<Array<IPopplerBatchablePage<TPage>>> = [];
    for (const item of items) {
        const current = groups.at(-1);
        const previous = current?.at(-1);
        if (
            current !== undefined &&
            previous !== undefined &&
            current.length < maxBatchPages &&
            previous.pageNumber + 1 === item.pageNumber &&
            previous.batchKey === item.batchKey
        ) {
            current.push(item);
        } else {
            groups.push([item]);
        }
    }
    return groups;
}

export function normalizePopplerPdfInfoRotation(rawRotation: number): TPdfPageQuarterRotation {
    if (!Number.isFinite(rawRotation)) {
        return 0;
    }
    const mod = ((Math.trunc(rawRotation) % 360) + 360) % 360;
    return mod === 90 || mod === 180 || mod === 270 ? mod : 0;
}

/**
 * Parses per-page rotation lines from `pdfinfo -f <first> -l <last>` stdout.
 * Poppler ignores non-integer `/Rotate` entries (for example PDF Real `90.0`)
 * and reports `0` here, matching what `pdftoppm` actually renders.
 */
export function parsePopplerPdfInfoRotations(stdout: string): Map<number, TPdfPageQuarterRotation> {
    const rotations = new Map<number, TPdfPageQuarterRotation>();
    for (const rawLine of stdout.split(/\r?\n/u)) {
        const match = PDFINFO_PAGE_ROTATION_RE.exec(rawLine.trim());
        if (!match) {
            continue;
        }
        const pageNumber = match[1] === undefined ? 1 : Number.parseInt(match[1], 10);
        const rawRotation = Number.parseInt(match[2] ?? '', 10);
        if (Number.isSafeInteger(pageNumber) && pageNumber >= 1 && Number.isFinite(rawRotation)) {
            rotations.set(pageNumber, normalizePopplerPdfInfoRotation(rawRotation));
        }
    }
    return rotations;
}

export function findPopplerRotationMismatches(
    pages: ReadonlyArray<{pageNumber: number; rotation: TPdfPageQuarterRotation}>,
    popplerRotations: ReadonlyMap<number, TPdfPageQuarterRotation>,
): IPopplerRotationMismatch[] {
    const mismatches: IPopplerRotationMismatch[] = [];
    for (const page of pages) {
        const popplerRotation = popplerRotations.get(page.pageNumber);
        if (popplerRotation !== undefined && popplerRotation !== page.rotation) {
            mismatches.push({
                pageNumber: page.pageNumber,
                expectedRotation: page.rotation,
                popplerRotation,
            });
        }
    }
    return mismatches;
}

function formatQpdfPageRanges(pageNumbers: readonly number[]): string {
    const sorted = [...new Set(pageNumbers)].sort((left, right) => left - right);
    const ranges: string[] = [];
    let start = sorted[0];
    let end = start;
    for (let index = 1; index < sorted.length; index += 1) {
        const pageNumber = sorted[index]!;
        if (end !== undefined && pageNumber === end + 1) {
            end = pageNumber;
        } else {
            if (start !== undefined && end !== undefined) {
                ranges.push(start === end ? String(start) : `${start}-${end}`);
            }
            start = pageNumber;
            end = pageNumber;
        }
    }
    if (start !== undefined && end !== undefined) {
        ranges.push(start === end ? String(start) : `${start}-${end}`);
    }
    return ranges.join(',');
}

/**
 * Formats absolute `qpdf --rotate=<deg>:<pages>` arguments that materialize
 * canonical integer `/Rotate` values on leaf page dictionaries for Poppler.
 */
export function buildQpdfCanonicalRotationArgs(
    mismatches: ReadonlyArray<Pick<IPopplerRotationMismatch, 'pageNumber' | 'expectedRotation'>>,
): string[] {
    const pagesByRotation = new Map<TPdfPageQuarterRotation, number[]>();
    for (const {pageNumber, expectedRotation} of mismatches) {
        const existing = pagesByRotation.get(expectedRotation);
        if (existing !== undefined) {
            existing.push(pageNumber);
        } else {
            pagesByRotation.set(expectedRotation, [pageNumber]);
        }
    }
    const args: string[] = [];
    for (const rotation of [0, 90, 180, 270] as const) {
        const pages = pagesByRotation.get(rotation);
        if (pages !== undefined && pages.length > 0) {
            args.push(`--rotate=${String(rotation)}:${formatQpdfPageRanges(pages)}`);
        }
    }
    return args;
}

/**
 * Probes Poppler's reported `/Rotate` only when at least one page has a
 * non-zero canonical rotation, and returns `qpdf --rotate` arguments only when
 * Poppler disagrees with native geometry (for example Real `/Rotate 90.0`).
 */
export async function resolvePopplerCanonicalRotationArgs(
    pages: ReadonlyArray<{pageNumber: number; rotation: TPdfPageQuarterRotation}>,
    readPdfInfoStdout: (firstPage: number, lastPage: number) => Promise<string>,
): Promise<string[]> {
    const rotatedPages = pages.filter((page) => page.rotation !== 0);
    if (rotatedPages.length === 0) {
        return [];
    }
    const firstPage = Math.min(...rotatedPages.map((page) => page.pageNumber));
    const lastPage = Math.max(...rotatedPages.map((page) => page.pageNumber));
    const stdout = await readPdfInfoStdout(firstPage, lastPage);
    return buildQpdfCanonicalRotationArgs(findPopplerRotationMismatches(rotatedPages, parsePopplerPdfInfoRotations(stdout)));
}
