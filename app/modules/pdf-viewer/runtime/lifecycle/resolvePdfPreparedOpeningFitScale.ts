import type { TPdfViewRotation } from '@contracts/shared';
import { projectPdfPageMetricForView } from '@app/modules/document-viewer/public';
import type { IDocumentOpenSurfaceSnapshot } from '@app/modules/document-viewer/public/openSurface';

export function resolvePdfPreparedOpeningFitScale(
    snapshot: IDocumentOpenSurfaceSnapshot,
    usesCustomZoom: boolean,
    viewRotation: TPdfViewRotation = 0,
): number | null {
    const frame = snapshot.openingPageFrame;
    const geometry = snapshot.openingPageGeometry;
    const isOpening =
        snapshot.phase === 'pending' ||
        snapshot.phase === 'geometry-committed' ||
        snapshot.phase === 'canvas-committed' ||
        snapshot.phase === 'viewport-committed';
    if (
        usesCustomZoom ||
        !isOpening ||
        !frame ||
        !geometry ||
        frame.generation !== snapshot.generation ||
        frame.pageNumber !== geometry.pageNumber ||
        geometry.width <= 0 ||
        geometry.height <= 0
    ) {
        return null;
    }

    if (typeof frame.scale === 'number' && Number.isFinite(frame.scale) && frame.scale > 0) {
        return frame.scale;
    }
    const projected = projectPdfPageMetricForView(geometry, viewRotation);
    const preparedWidth = Number.parseFloat(frame.style.width ?? '');
    return Number.isFinite(preparedWidth) && preparedWidth > 0 && projected.width > 0 ? preparedWidth / projected.width : null;
}
