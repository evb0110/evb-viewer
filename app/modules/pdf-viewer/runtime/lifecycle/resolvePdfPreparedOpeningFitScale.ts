import type {TPdfViewRotation} from '@contracts/shared';
import {normalizePageMetrics, projectPdfPageMetricForView, type IDocumentOpenSurfaceSnapshot} from '@app/modules/document-viewer/public';

export function resolvePdfPreparedOpeningFitScale(
    snapshot: IDocumentOpenSurfaceSnapshot,
    usesCustomZoom: boolean,
    viewRotation: TPdfViewRotation = 0,
    equalizePageWidths = false,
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
    let projected = projectPdfPageMetricForView(geometry, viewRotation);
    if (equalizePageWidths) {
        if (geometry.pages && geometry.pages.length === geometry.pageCount) {
            const metrics = normalizePageMetrics({
                pageMetrics: geometry.pages.map((page) => {
                    const turned = page.rotation === 90 || page.rotation === 270;
                    return {
                        width: (turned ? page.heightPoints : page.widthPoints) * page.userUnit,
                        height: (turned ? page.widthPoints : page.heightPoints) * page.userUnit,
                        rotation: page.rotation,
                        userUnit: page.userUnit,
                    };
                }),
                totalPages: geometry.pageCount,
                fallbackWidth: null,
                fallbackHeight: null,
                viewRotation,
                equalizeWidths: true,
            });
            projected = metrics[geometry.pageNumber - 1] ?? projected;
        } else {
            const metrics = normalizePageMetrics({
                pageMetrics: [
                    {
                        width: geometry.width,
                        height: geometry.height,
                    },
                ],
                totalPages: 1,
                fallbackWidth: geometry.widestPageWidth ?? geometry.width,
                fallbackHeight: geometry.tallestPageHeight ?? geometry.height,
                viewRotation,
                equalizeWidths: true,
            });
            projected = metrics[0] ?? projected;
        }
    }
    const preparedWidth = Number.parseFloat(frame.style.width ?? '');
    return Number.isFinite(preparedWidth) && preparedWidth > 0 && projected.width > 0 ? preparedWidth / projected.width : null;
}
