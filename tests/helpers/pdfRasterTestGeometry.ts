import { PDF_POINTS_PER_INCH } from '@pdf-core/imageExportResolution';
import { normalizePdfPageRotation } from '@pdf-core/pdfPageRotation';

function normalizeUserUnit(userUnit?: number): number {
    return typeof userUnit === 'number' && Number.isFinite(userUnit) && userUnit > 0 ? userUnit : 1;
}

export function scalePdfSourceDpiForUserUnit(rawDpi: number, userUnit?: number): number {
    if (!Number.isFinite(rawDpi) || rawDpi <= 0) {
        return rawDpi;
    }
    const unit = normalizeUserUnit(userUnit);
    return unit === 1 ? rawDpi : Math.max(1, Math.round(rawDpi / unit));
}

export function resolvePdfRasterDimensions(
    page: { widthPoints: number; heightPoints: number; rotation?: number | undefined; userUnit?: number | undefined },
    physicalDpi: number,
): { widthPx: number; heightPx: number } {
    const rotation = normalizePdfPageRotation(page.rotation);
    const userUnit = normalizeUserUnit(page.userUnit);
    const swapsAxes = rotation === 90 || rotation === 270;
    const widthPts = (swapsAxes ? page.heightPoints : page.widthPoints) * userUnit;
    const heightPts = (swapsAxes ? page.widthPoints : page.heightPoints) * userUnit;
    return {
        widthPx: Math.max(1, Math.ceil((widthPts * physicalDpi) / PDF_POINTS_PER_INCH)),
        heightPx: Math.max(1, Math.ceil((heightPts * physicalDpi) / PDF_POINTS_PER_INCH)),
    };
}
