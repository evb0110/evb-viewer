import { describe, expect, it } from 'vitest';
import { ref } from 'vue';
import {
    resolveHostedDocumentControllers,
    resolveTabLifecycleStates,
    type IDocumentHostRetentionContext,
} from '@app/modules/workspace-shell/tabs/resolveTabLifecycleStates';
import type { IEditorPaneState } from '@contracts/editorPanes';
import type { ITab } from '@app/types/tabs';
import { requirePaneId } from '@contracts/editorPanes';
import { requireTabId } from '@contracts/windowTabs';

function tab(id: string): ITab {
    return { id };
}

function pane(id: string, activeTabId: string, tabIds: string[]): IEditorPaneState {
    return {
        paneId: requirePaneId(id),
        activeTabId: requireTabId(activeTabId),
        tabIds: tabIds.map((tabId) => requireTabId(tabId)),
    };
}

describe('tab session memory policy', () => {
    it('keeps dirty inactive tabs warm', () => {
        const states = resolveTabLifecycleStates({
            tabs: [tab('a'), tab('b'), tab('c')],
            dirtyTabIds: new Set(['b']),
            documentTabIds: new Set(['a', 'b']),
            panes: [pane('pane-1', 'a', ['a', 'b', 'c'])],
            activationOrder: ['a', 'c', 'b'],
            policy: 'aggressive',
            tier: 'low',
            targetWarmViewers: 0,
        });

        expect(
            Object.fromEntries(
                states.map((state) => [
                    state.tabId,
                    {
                        shouldMountHost: state.shouldMountHost,
                        temperature: state.temperature,
                    },
                ]),
            ),
        ).toEqual({
            a: {
                shouldMountHost: true,
                temperature: 'hot',
            },
            b: {
                shouldMountHost: true,
                temperature: 'warm',
            },
            c: {
                shouldMountHost: false,
                temperature: 'cold',
            },
        });
    });

    it.each([
        {
            policy: 'conservative' as const,
            expectedWarmTabIds: ['d'],
        },
        {
            policy: 'aggressive' as const,
            expectedWarmTabIds: [],
        },
    ])('caps low-tier inactive warm tabs in $policy mode', ({ policy, expectedWarmTabIds }) => {
        const states = resolveTabLifecycleStates({
            dirtyTabIds: new Set(),
            documentTabIds: new Set(['a', 'b', 'c', 'd']),
            tabs: [tab('a'), tab('b'), tab('c'), tab('d')],
            panes: [pane('pane-1', 'a', ['a', 'b', 'c', 'd'])],
            activationOrder: ['a', 'd', 'b', 'c'],
            policy,
            tier: 'low',
            targetWarmViewers: 5,
        });

        expect(states.filter((state) => state.temperature === 'warm').map((state) => state.tabId)).toEqual(expectedWarmTabIds);
    });

    it('keeps an inactive tab with an active open transaction mounted in aggressive mode', () => {
        const states = resolveTabLifecycleStates({
            tabs: [tab('a'), tab('b')],
            dirtyTabIds: new Set(),
            openingTabIds: new Set(['a']),
            documentTabIds: new Set(),
            panes: [pane('pane-1', 'b', ['a', 'b'])],
            activationOrder: ['b', 'a'],
            policy: 'aggressive',
            tier: 'low',
            targetWarmViewers: 0,
        });

        expect(states.find((state) => state.tabId === 'a')).toMatchObject({
            temperature: 'warm',
            shouldMountHost: true,
        });
    });

    it('keeps an inactive Start tab mounted while its combine runs, and lets it go after', () => {
        const resolve = (startBusyTabIds: ReadonlySet<string>) =>
            resolveTabLifecycleStates({
                tabs: [tab('combine'), tab('settings')],
                dirtyTabIds: new Set(),
                startBusyTabIds,
                documentTabIds: new Set(),
                panes: [pane('pane-1', 'settings', ['combine', 'settings'])],
                activationOrder: ['settings', 'combine'],
                policy: 'aggressive',
                tier: 'low',
                targetWarmViewers: 0,
            }).find((state) => state.tabId === 'combine');

        expect(resolve(new Set(['combine']))).toMatchObject({ temperature: 'warm', shouldMountHost: true });
        expect(resolve(new Set())).toMatchObject({ temperature: 'cold', shouldMountHost: false });
    });

    it('keeps an inactive tab mounted under aggressive policy while a view hold is active', () => {
        const resolve = (viewHeldTabIds: ReadonlySet<string>) =>
            resolveTabLifecycleStates({
                tabs: [tab('cleanup'), tab('reader')],
                dirtyTabIds: new Set(),
                viewHeldTabIds,
                documentTabIds: new Set(['cleanup', 'reader']),
                panes: [pane('pane-1', 'reader', ['cleanup', 'reader'])],
                activationOrder: ['reader', 'cleanup'],
                policy: 'aggressive',
                tier: 'low',
                targetWarmViewers: 0,
            }).find((state) => state.tabId === 'cleanup');

        expect(resolve(new Set(['cleanup']))).toMatchObject({ temperature: 'warm', shouldMountHost: true });
        expect(resolve(new Set())).toMatchObject({ temperature: 'cold', shouldMountHost: false });
    });

    it('retains the document host under aggressive policy while live jobs or pending Optimize results exist, while evicting viewer presentation', () => {
        const states = resolveTabLifecycleStates({
            tabs: [tab('bg'), tab('active')],
            dirtyTabIds: new Set(),
            documentTabIds: new Set(['bg', 'active']),
            panes: [pane('pane-1', 'active', ['bg', 'active'])],
            activationOrder: ['active', 'bg'],
            policy: 'aggressive',
            tier: 'low',
            targetWarmViewers: 0,
        });
        const tabLifecycleById = Object.fromEntries(states.map((state) => [state.tabId, state]));
        // Viewer presentation is evicted for the background tab independently of document-host retention.
        expect(tabLifecycleById.bg).toMatchObject({ temperature: 'cold', shouldMountHost: false });
        expect(tabLifecycleById.active).toMatchObject({ temperature: 'hot', shouldMountHost: true });

        const bgController = { id: 'bg', operationLease: { isBusy: ref(false) } };
        const activeController = { id: 'active', operationLease: { isBusy: ref(false) } };
        const bgActivity = ref<unknown[]>([]);
        const bgConverting = ref(false);
        const documentContexts = new Map<typeof bgController, IDocumentHostRetentionContext>([
            [bgController, { file: { conversionState: ref({ isConverting: bgConverting.value }) }, documentActivity: bgActivity }],
            [activeController, { file: { conversionState: ref({ isConverting: false }) }, documentActivity: ref([]) }],
        ]);
        const resolveHosted = () =>
            resolveHostedDocumentControllers({
                documentSessionsByTabId: { bg: bgController, active: activeController },
                tabLifecycleById,
                documentContexts,
            });

        // Idle background document is evicted.
        expect(resolveHosted()).toEqual([activeController]);

        // Non-lease-holding jobs (raster-export after pin, OCR recognition, hidden optimize run) retain the host.
        for (const item of [
            { id: 'raster-export', kind: 'raster-export' },
            { id: 'ocr', kind: 'ocr' },
            { id: 'optimize', kind: 'optimize' },
            { id: 'optimize', kind: 'optimize', settled: 'success' },
        ]) {
            bgActivity.value = [item];
            expect(resolveHosted()).toEqual([bgController, activeController]);
        }

        // Once all jobs and pending outcomes clear, the cold background host is released.
        bgActivity.value = [];
        expect(resolveHosted()).toEqual([activeController]);
    });
});
