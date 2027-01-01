import type { IPdfSemanticAnchor } from '@contracts/recentReadingView';
import { createPageNavigationRequest } from '@app/modules/document-viewer/public/navigation';
import type { IDocumentOpenSurfaceSession } from '@app/modules/document-viewer/public/openSurface';

/**
 * Claims the opening surface at the tab's retained page or reading anchor
 * (or page 1 for a fresh open).
 */
export function beginOpenSurfaceWithPageShape(
    openSurface: IDocumentOpenSurfaceSession,
    identity: Parameters<IDocumentOpenSurfaceSession['begin']>[0],
    initialPlace: number | IPdfSemanticAnchor,
) {
    const retainedAnchor = typeof initialPlace === 'number' ? null : initialPlace;
    const openingPage = retainedAnchor?.page ?? (typeof initialPlace === 'number' ? initialPlace : initialPlace.page);
    openSurface.begin(identity, null, openingPage);
    if (retainedAnchor) {
        openSurface.navigate(createPageNavigationRequest(openingPage, 'restore', retainedAnchor));
    }
}
