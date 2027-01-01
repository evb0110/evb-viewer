import type { IAnnotationMarkerRect } from '@app/types/annotations';
import { normalizeMarkerRectValues } from '@app/modules/pdf-viewer/engine/annotation-geometry/pdfMarkerRect';

export function normalizeMarkerRect(rect: IAnnotationMarkerRect | null | undefined): IAnnotationMarkerRect | null {
    if (!rect) {
        return null;
    }
    return normalizeMarkerRectValues(
        Number.isFinite(rect.left) ? rect.left : 0,
        Number.isFinite(rect.top) ? rect.top : 0,
        Number.isFinite(rect.width) ? rect.width : 0,
        Number.isFinite(rect.height) ? rect.height : 0,
        { clampSizeToRemaining: true },
    );
}
