import type { ITab } from '@app/types/tabs';
import type { IStartPresentation } from '@app/types/startSection';

export function pruneStartPresentationByTabId(startPresentationByTabId: Record<string, IStartPresentation>, tabs: Array<Pick<ITab, 'id'>>) {
    const tabIds = new Set(tabs.map((tab) => tab.id));
    let pruned = false;
    const nextStartPresentationByTabId: Record<string, IStartPresentation> = {};

    for (const [tabId, presentation] of Object.entries(startPresentationByTabId)) {
        if (!tabIds.has(tabId)) {
            pruned = true;
            continue;
        }

        nextStartPresentationByTabId[tabId] = presentation;
    }

    return pruned ? nextStartPresentationByTabId : startPresentationByTabId;
}
