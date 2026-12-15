// @vitest-environment happy-dom

import { describe, expect, it, vi } from 'vitest';
import { computed, effectScope, nextTick, ref, shallowRef } from 'vue';
import { useShellWorkspaceToolbar } from '@app/modules/workspace-shell/composables/useShellWorkspaceToolbar';
import {
    createDefaultWorkspaceToolbarSnapshot,
    type IReaderToolbarState,
    type IWorkspaceToolbarSnapshot,
} from '@app/types/workspaceExpose';
import { requireDocumentRef } from '@contracts/documentRef';
import { requireDocumentRevisionToken } from '@contracts/documentRevision';
import { requireEpochMs } from '@contracts/timestamps';
import {
    createWorkspaceDocumentController,
    type IWorkspaceDocumentController,
} from '@app/modules/workspace-shell/document-sessions/workspaceDocumentController';
import { cast } from '@tests/helpers/cast';
import { createWorkspaceExposeFixture } from '@tests/unit/app/modules/workspace-shell/workspaceTestFixtures';

function createSnapshot(overrides: Partial<IWorkspaceToolbarSnapshot> = {}): IWorkspaceToolbarSnapshot {
    return { ...createDefaultWorkspaceToolbarSnapshot(), ...overrides };
}

function createSession(tabId: string, snapshot: Partial<IWorkspaceToolbarSnapshot> = {}) {
    const session = createWorkspaceDocumentController({ tabId });
    session.commitFile({
        originalPath: requireDocumentRef(`/docs/${tabId}.pdf`),
        isDjvu: false,
        revisionInfo: {
            version: 1,
            documentRef: requireDocumentRef(`/tmp/${tabId}-working-copy.pdf`),
            authority: 'electron-working-copy',
            contentRevision: 1,
            mintedAt: requireEpochMs(1),
            token: requireDocumentRevisionToken(`${tabId}-revision`),
        },
    });
    session.getView(tabId)?.publishToolbarSnapshot(createSnapshot(snapshot));
    return session;
}

// A mounted reader as DocumentWorkspace lends it: its toolbar state and handlers.
function mountReader(session: IWorkspaceDocumentController, tabId: string, state: Partial<IReaderToolbarState> = {}) {
    const listeners = { save: vi.fn(), 'update:zoom': vi.fn(), 'open-scan-cleanup': vi.fn() };
    const workspace = createWorkspaceExposeFixture({
        closeAllDropdowns: vi.fn(),
        readerToolbar: {
            readState: () => ({
                snapshot: createSnapshot({ hasPdf: true, toolbarHasPdf: true, currentPage: 4, totalPages: 9 }),
                hasPdf: true,
                isOpeningDocument: false,
                ocrWorkingCopyPath: null,
                ocrPopupOpen: false,
                zoomDropdownOpen: true,
                pageDropdownOpen: false,
                ...state,
            }),
            listeners,
        },
    });
    session.attachWorkspace(tabId, workspace);
    return { workspace, listeners };
}

function useToolbar(activeTab: { value: { session: IWorkspaceDocumentController; tabId: string } | null }) {
    const activeDocumentSession = computed(() => activeTab.value?.session ?? null);
    return useShellWorkspaceToolbar({
        activeDocumentSession,
        activeDocumentView: computed(() => activeTab.value?.session.getView(activeTab.value.tabId) ?? null),
        readerToolbar: ref(null),
        assistantToggleShown: ref(false),
        isToolbarHidden: () => false,
    });
}

describe('useShellWorkspaceToolbar', () => {
    it('keeps the compact menu open for its own focus and closes it for another dialog', async () => {
        const scope = effectScope();
        const toolbar = scope.run(() => useToolbar(shallowRef(null)))!;
        await nextTick();
        toolbar.shellToolbarAppMenuOpen.value = true;
        const menu = document.createElement('div');
        menu.setAttribute('role', 'dialog');
        menu.classList.add('compact-task-menu-dialog');
        const menuButton = document.createElement('button');
        menu.append(menuButton);
        document.body.append(menu);
        menuButton.dispatchEvent(new FocusEvent('focusin', { bubbles: true }));
        expect(toolbar.shellToolbarAppMenuOpen.value).toBe(true);

        const dialog = document.createElement('div');
        dialog.setAttribute('role', 'dialog');
        const dialogButton = document.createElement('button');
        dialog.append(dialogButton);
        document.body.append(dialog);
        dialogButton.dispatchEvent(new FocusEvent('focusin', { bubbles: true }));
        expect(toolbar.shellToolbarAppMenuOpen.value).toBe(false);
        scope.stop();
        menu.remove();
        dialog.remove();
    });
    it('shows a view whose workspace has not mounted from its retained snapshot, with no reader commands', () => {
        const session = createSession('tab-1', { hasPdf: true, toolbarHasPdf: true, canSave: true, currentPage: 12, totalPages: 80 });
        const toolbar = useToolbar(shallowRef({ session, tabId: 'tab-1' }));

        expect(toolbar.readerToolbarState.value).toMatchObject({
            snapshot: { canSave: true, currentPage: 12, totalPages: 80 },
            hasPdf: true,
            isOpeningDocument: false,
            ocrWorkingCopyPath: '/tmp/tab-1-working-copy.pdf',
            zoomDropdownOpen: false,
        });
        expect(toolbar.readerToolbarListeners.value).toEqual({});
    });

    it('exposes the document mutation lock separately from documentBusy so More tools keeps reading controls live', () => {
        const session = createSession('tab-1', { hasPdf: true, toolbarHasPdf: true, totalPages: 8 });
        const toolbar = useToolbar(shallowRef({ session, tabId: 'tab-1' }));
        expect(toolbar.shellToolbarDocumentBusy.value).toBe(false);
        expect(toolbar.shellToolbarMutationLocked.value).toBe(false);

        session
            .getView('tab-1')
            ?.publishToolbarSnapshot(createSnapshot({ hasPdf: true, toolbarHasPdf: true, totalPages: 8, isMutationLocked: true }));
        expect(toolbar.shellToolbarDocumentBusy.value).toBe(false);
        expect(toolbar.shellToolbarMutationLocked.value).toBe(true);
    });

    it('rebinds the one toolbar to whichever view becomes active and closes the popovers of the view it leaves', async () => {
        const first = createSession('tab-1');
        const second = createSession('tab-2');
        const firstReader = mountReader(first, 'tab-1', { physicalPage: 4 });
        const secondReader = mountReader(second, 'tab-2', { physicalPage: 7, zoomDropdownOpen: false });
        const activeTab = shallowRef({ session: first, tabId: 'tab-1' });
        const toolbar = useToolbar(activeTab);

        expect(toolbar.readerToolbarState.value).toMatchObject({ physicalPage: 4, zoomDropdownOpen: true });
        expect(toolbar.readerToolbarListeners.value).toBe(firstReader.listeners);

        activeTab.value = { session: second, tabId: 'tab-2' };
        await nextTick();

        expect(toolbar.readerToolbarState.value).toMatchObject({ physicalPage: 7, zoomDropdownOpen: false });
        expect(toolbar.readerToolbarListeners.value).toBe(secondReader.listeners);
        expect(firstReader.workspace.closeAllDropdowns).toHaveBeenCalledOnce();
        expect(secondReader.workspace.closeAllDropdowns).not.toHaveBeenCalled();
    });

    it('runs More tools commands on the active view through the same handlers as its toolbar', () => {
        const session = createSession('tab-1');
        const { workspace, listeners } = mountReader(session, 'tab-1');
        const toolbar = useToolbar(shallowRef({ session, tabId: 'tab-1' }));
        const menu = cast<Record<string, (...args: unknown[]) => void>>(toolbar.windowMenuListeners.value);

        menu.save!();
        menu['open-scan-cleanup']!();
        menu['open-ocr']!();
        menu['print-current-page']!();
        menu['set-view-mode']!('facing');

        expect(listeners.save).toHaveBeenCalledOnce();
        expect(listeners['open-scan-cleanup']).toHaveBeenCalledOnce();
        expect(workspace.handleOpenOcr).toHaveBeenCalledOnce();
        expect(workspace.handlePrintCurrentPage).toHaveBeenCalledOnce();
        expect(workspace.handleViewModeFacing).toHaveBeenCalledOnce();
        expect(menu).not.toHaveProperty('update:zoom');
    });

    it('closes the active view popovers when a window menu opens', () => {
        const session = createSession('tab-1');
        const { workspace } = mountReader(session, 'tab-1');
        const toolbar = useToolbar(shallowRef({ session, tabId: 'tab-1' }));

        toolbar.shellToolbarOverflowMenuOpen.value = true;
        toolbar.shellToolbarAppMenuOpen.value = true;

        expect(toolbar.shellToolbarOverflowMenuOpen.value).toBe(false);
        expect(workspace.closeAllDropdowns).toHaveBeenCalledTimes(2);
    });
});
