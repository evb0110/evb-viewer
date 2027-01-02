import { beforeEach, describe, expect, it, vi } from 'vitest';
import { computed, nextTick, ref, shallowRef } from 'vue';
import { useMenuSync } from '@app/modules/workspace-shell/composables/useMenuSync';
import { useWorkspaceShellState } from '@app/modules/workspace-shell/composables/useWorkspaceShellState';
import { createWorkspaceDocumentController } from '@app/modules/workspace-shell/document-sessions/workspaceDocumentController';
import {
    createDefaultWorkspaceToolbarSnapshot,
    createDefaultWorkspaceViewerCapabilities,
    type IWorkspaceToolbarSnapshot,
} from '@app/types/workspaceExpose';
import type { ITabContextAvailability } from '@app/types/tabContextMenu';
import { createPlatformApiFixture } from '@tests/helpers/createPlatformApiFixture';
import { cast } from '@tests/helpers/cast';

const mocks = vi.hoisted(() => ({
    setMenuDocumentState: vi.fn(async () => {}),
    setMenuTabCount: vi.fn(async () => {}),
}));
const mockPlatformApi = createPlatformApiFixture({
    overrides: {
        documentMenu: {
            setMenuDocumentState: mocks.setMenuDocumentState,
            setMenuTabCount: mocks.setMenuTabCount,
        },
    },
});

vi.mock('@app/utils/platform', () => ({ getPlatformAPI: () => mockPlatformApi }));

function presentedSnapshot(overrides: Partial<IWorkspaceToolbarSnapshot> = {}): IWorkspaceToolbarSnapshot {
    return {
        ...createDefaultWorkspaceToolbarSnapshot(),
        hasPdf: true,
        initialVisualReady: true,
        currentPage: 1,
        totalPages: 40,
        zoom: 1.25,
        effectiveZoom: 1.25,
        zoomMode: 'custom',
        viewerCapabilities: { ...createDefaultWorkspaceViewerCapabilities(), pdfDocument: true, saveAs: true },
        ...overrides,
    };
}

// The shell's real wiring around one tab whose view publishes the toolbar the test sets.
function mountMenuSync(snapshot: IWorkspaceToolbarSnapshot) {
    const session = createWorkspaceDocumentController({
        tabId: 'tab-1',
        assignment: { fileName: snapshot.hasPdf ? 'document.pdf' : null, originalPath: null, isDirty: false, isDjvu: false },
    });
    const view = session.getView('tab-1')!;
    view.publishToolbarSnapshot(snapshot);
    const tabs = ref([{ id: 'tab-1' }]);
    const availability = shallowRef<Record<string, ITabContextAvailability>>({});
    const activeDocumentSession = shallowRef(session);
    const activeDocumentView = computed(() => view);
    useMenuSync({
        activeDocumentView,
        activePaneId: ref('pane-1'),
        shellState: useWorkspaceShellState({ activeDocumentSession, activeDocumentView, tabs: cast(tabs) }),
        tabContextAvailabilityByPane: availability,
    });
    return {
        tabs,
        availability,
        publish: (overrides: Partial<IWorkspaceToolbarSnapshot>) =>
            view.publishToolbarSnapshot({ ...view.toolbarSnapshot.value, ...overrides }),
    };
}

describe('useMenuSync', () => {
    beforeEach(() => {
        vi.clearAllMocks();
    });

    it('reports the active document and the tab count, then each again only when it changes', async () => {
        const menu = mountMenuSync(presentedSnapshot());
        await nextTick();
        expect(mocks.setMenuDocumentState).toHaveBeenCalledExactlyOnceWith(
            expect.objectContaining({ hasDocument: true, interactive: true, canSave: false, canSaveAs: true, canPrint: false }),
        );
        expect(mocks.setMenuTabCount).toHaveBeenCalledExactlyOnceWith(1);

        menu.tabs.value.push({ id: 'tab-2' });
        await nextTick();
        expect(mocks.setMenuTabCount).toHaveBeenLastCalledWith(2);
        expect(mocks.setMenuDocumentState).toHaveBeenCalledOnce();

        menu.publish({ canSave: true });
        await nextTick();
        expect(mocks.setMenuDocumentState).toHaveBeenLastCalledWith(expect.objectContaining({ canSave: true }));
        expect(mocks.setMenuDocumentState).toHaveBeenCalledTimes(2);
        expect(mocks.setMenuTabCount).toHaveBeenCalledTimes(2);
    });

    it('sends nothing while the reader pages and zooms, until a zoom changes a menu item', async () => {
        const menu = mountMenuSync(presentedSnapshot());
        await nextTick();
        vi.clearAllMocks();

        for (let page = 2; page <= 40; page += 1) {
            menu.publish({ currentPage: page });
            await nextTick();
        }
        for (const zoom of [1.5, 1.75, 2, 0.75, 0.5]) {
            menu.publish({ zoom, effectiveZoom: zoom });
            await nextTick();
        }
        expect(mocks.setMenuDocumentState).not.toHaveBeenCalled();
        expect(mocks.setMenuTabCount).not.toHaveBeenCalled();

        menu.publish({ zoom: 1, effectiveZoom: 1 });
        await nextTick();
        expect(mocks.setMenuDocumentState).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({ isActualSizeActive: true }));
    });

    it('enables closing a tab and creating a pane from the active pane', async () => {
        const menu = mountMenuSync(presentedSnapshot());
        await nextTick();
        expect(mocks.setMenuDocumentState).toHaveBeenLastCalledWith(expect.objectContaining({ canCloseTab: false, canCreatePane: false }));

        menu.availability.value = {
            'pane-1': cast<ITabContextAvailability>({ canClose: true, splitEmpty: { right: true, down: false } }),
        };
        await nextTick();
        expect(mocks.setMenuDocumentState).toHaveBeenLastCalledWith(expect.objectContaining({ canCloseTab: true, canCreatePane: true }));
    });

    it('disables every commit while a job owns the document and keeps reading items live', async () => {
        const menu = mountMenuSync(
            presentedSnapshot({
                canSave: true,
                canUndo: true,
                canRedo: true,
                canRepairSave: true,
                canOptimizePdf: true,
                canExportDocx: true,
                canNavigateBack: true,
                selectedPageCount: 2,
                viewerCapabilities: {
                    ...createDefaultWorkspaceViewerCapabilities(),
                    pdfDocument: true,
                    pdfMutationActions: true,
                    saveAs: true,
                    print: true,
                    continuousScroll: true,
                    viewMode: true,
                },
            }),
        );
        const commits = {
            canSave: true,
            canSaveAs: true,
            canRepairSave: true,
            canOptimizePdf: true,
            canPrint: true,
            canExportDocx: true,
            canExportRaster: true,
            canUndo: true,
            canRedo: true,
            canMutatePages: true,
        };
        const reading = { interactive: true, canNavigateBack: true, canContinuousScroll: true, supportsViewMode: true };
        await nextTick();
        expect(mocks.setMenuDocumentState).toHaveBeenLastCalledWith(expect.objectContaining({ ...commits, ...reading }));

        menu.publish({ isMutationLocked: true });
        await nextTick();
        expect(mocks.setMenuDocumentState).toHaveBeenLastCalledWith(
            expect.objectContaining({
                ...Object.fromEntries(Object.keys(commits).map((key) => [key, false])),
                ...reading,
            }),
        );

        menu.publish({ isMutationLocked: false });
        await nextTick();
        expect(mocks.setMenuDocumentState).toHaveBeenLastCalledWith(expect.objectContaining({ ...commits, ...reading }));
    });

    it('keeps the DOCX menu command available as a cancellation action while exporting', async () => {
        const menu = mountMenuSync(presentedSnapshot({ canExportDocx: true }));
        await nextTick();
        menu.publish({ canExportDocx: false, isExportingDocx: true, isAnySaving: true });
        await nextTick();

        expect(mocks.setMenuDocumentState).toHaveBeenLastCalledWith(
            expect.objectContaining({ canExportDocx: true, isExportingDocx: true }),
        );
    });

    it('clears checked view flags when no document is open', async () => {
        mountMenuSync(createDefaultWorkspaceToolbarSnapshot());
        await nextTick();

        expect(mocks.setMenuDocumentState).toHaveBeenLastCalledWith(
            expect.objectContaining({
                hasDocument: false,
                interactive: false,
                canContinuousScroll: false,
                continuousScroll: false,
                supportsViewMode: false,
                supportsViewRotation: false,
                isActualSizeActive: false,
                isFitWidthActive: false,
                isFitHeightActive: false,
            }),
        );
    });
});
