import { PDF_POINTS_PER_INCH } from '@pdf-core/imageExportResolution';

const DPI_INTEGER_SNAP_EPSILON = 1e-9;

export type TPdfPageQuarterRotation = 0 | 90 | 180 | 270;

export interface IPdfPageBoxGeometry {
    xPoints: number;
    yPoints: number;
    widthPoints: number;
    heightPoints: number;
    rotation?: number | undefined;
    popplerRotation?: number | null | undefined;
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
 * image CTM or native dominant-image points) into physical DPI.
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
