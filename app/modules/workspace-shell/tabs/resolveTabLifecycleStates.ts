import type { TTabMemoryPolicy } from '@contracts/shared';
import type { IEditorPaneState } from '@contracts/editorPanes';
import { parseTabId } from '@contracts/windowTabs';
import type { THostResourceTier } from '@contracts/hostResourceProfile';
import type { ITab } from '@app/types/tabs';
import type { ITabLifecycleState, TTabTemperature } from '@app/modules/workspace-shell/tabs/tabSessionStoreTypes';

export function resolveTabLifecycleStates(options: {
    tabs: ITab[];
    /** Tabs with unsaved changes stay mounted so they can be saved. */
    dirtyTabIds: ReadonlySet<string>;
    /** Tabs with an active open transaction stay mounted until the open settles or closes. */
    openingTabIds?: ReadonlySet<string>;
    /** Tabs whose Start runs a combine stay mounted until it ends; unmounting would cancel it. */
    startBusyTabIds?: ReadonlySet<string>;
    /** Tabs with an active assistant turn stay mounted so background document tools work without switching focus. */
    assistantBusyTabIds?: ReadonlySet<string>;
    /** Tabs whose mounted view holds live background work (such as Scan Cleanup detection) stay mounted. */
    viewHeldTabIds?: ReadonlySet<string>;
    documentTabIds: ReadonlySet<string>;
    panes: IEditorPaneState[];
    /** Tabs staged behind their pane's shown tab are laid out and painting, as shown tabs are. */
    stagedTabIds?: readonly string[];
    activationOrder: string[];
    policy: TTabMemoryPolicy;
    tier: THostResourceTier;
    targetWarmViewers: number;
}): ITabLifecycleState[] {
    const tierWarmCap = options.tier === 'low' ? 1 : Number.POSITIVE_INFINITY;
    const warmCount = options.policy === 'conservative' ? Math.min(options.targetWarmViewers, tierWarmCap) : 0;
    const tabIds = new Set(
        options.tabs.flatMap((tab) => {
            const tabId = parseTabId(tab.id);
            return tabId === null ? [] : [tabId];
        }),
    );
    const visibleTabIds = new Set([
        ...options.panes.flatMap((pane) => (pane.activeTabId ? [pane.activeTabId] : [])),
        ...(options.stagedTabIds ?? []),
    ]);
    const recentWarmTabIds = options.activationOrder
        .flatMap((tabId) => {
            const parsedTabId = parseTabId(tabId);
            return parsedTabId !== null ? [parsedTabId] : [];
        })
        .filter((tabId) => tabIds.has(tabId) && !visibleTabIds.has(tabId))
        .slice(0, warmCount);
    const warmTabIds = new Set([...recentWarmTabIds]);

    return options.tabs.map((tab) => {
        const tabId = parseTabId(tab.id);
        const isHot = tabId !== null && visibleTabIds.has(tabId);
        const isSaveProtected = options.dirtyTabIds.has(tab.id);
        const isOpenProtected = options.openingTabIds?.has(tab.id) === true;
        const isStartProtected = options.startBusyTabIds?.has(tab.id) === true;
        const isAssistantProtected = options.assistantBusyTabIds?.has(tab.id) === true;
        const isViewHeldProtected = options.viewHeldTabIds?.has(tab.id) === true;
        const isProtected = isSaveProtected || isOpenProtected || isStartProtected || isAssistantProtected || isViewHeldProtected;
        const isWarm = !isHot && ((tabId !== null && warmTabIds.has(tabId)) || isProtected);
        const temperature: TTabTemperature = isHot ? 'hot' : isWarm ? 'warm' : 'cold';

        return {
            tabId: tab.id,
            temperature,
            shouldMountHost: isHot || (isWarm && (options.documentTabIds.has(tab.id) || isProtected)),
        };
    });
}

export interface IDocumentHostRetentionContext {
    file: { conversionState: { value: { isConverting: boolean } } };
    documentActivity: { value: readonly unknown[] };
}

/**
 * Resolves which document session hosts must stay mounted, independent of
 * viewer presentation eviction in `resolveTabLifecycleStates`.
 * A document stays hosted while any tab viewing it mounts a workspace, while it
 * converts, while it holds an operation lease, or while any running job or
 * settled outcome awaiting dismissal remains in `documentActivity`.
 */
export function resolveHostedDocumentControllers<TController extends { operationLease: { isBusy: { value: boolean } } }>(options: {
    documentSessionsByTabId: Record<string, TController>;
    tabLifecycleById: Record<string, ITabLifecycleState>;
    documentContexts: ReadonlyMap<TController, IDocumentHostRetentionContext>;
}): TController[] {
    return [
        ...new Set(
            Object.entries(options.documentSessionsByTabId).flatMap(([tabId, controller]) => {
                const context = options.documentContexts.get(controller);
                const keepViewerMounted = options.tabLifecycleById[tabId]?.shouldMountHost !== false;
                const hasLiveWork =
                    context?.file.conversionState.value.isConverting === true ||
                    controller.operationLease.isBusy.value ||
                    (context?.documentActivity.value.length ?? 0) > 0;
                return keepViewerMounted || hasLiveWork ? [controller] : [];
            }),
        ),
    ];
}
