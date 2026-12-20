// @vitest-environment happy-dom
import { afterEach, describe, expect, it, vi } from 'vitest';
import { delay } from 'es-toolkit/promise';
import { computed, effectScope, ref, shallowRef } from 'vue';
import { useBrowserMenuItems } from '@app/composables/useBrowserMenuItems';
import { useAppShellDirectionalTabs } from '@app/modules/workspace-shell/composables/useAppShellDirectionalTabs';
import { cast } from '@tests/helpers/cast';
import { requireDocumentRef } from '@contracts/documentRef';
import type { IWorkspaceExpose } from '@app/types/workspaceExpose';
import { registerTabsMenuBindings } from '@app/modules/workspace-shell/menu/registerTabsMenuBindings';
import { createElectronPlatformApiFixture } from '@tests/helpers/createElectronPlatformApiFixture';
import { createWorkspaceExposeFixture } from '@tests/unit/app/modules/workspace-shell/workspaceTestFixtures';

async function flushMicrotasks() {
    await Promise.resolve();
    await Promise.resolve();
    await delay(0);
}

function createDeps(overrides: Partial<Parameters<typeof registerTabsMenuBindings>[1]> = {}) {
    return {
        isActive: ref(true),
        activeWorkspace: ref<IWorkspaceExpose | null>(null),
        activeTabId: ref<string | null>(null),
        createTab: vi.fn(() => ({ id: 'tab-1' })),
        handleCloseTab: vi.fn(async (_tabId: string) => {}),
        handleFallbackToolbarOpenFile: vi.fn(async () => {}),
        openPathInAppropriateTab: vi.fn(async (_path: string) => true),
        openPathsInAppropriateTab: vi.fn(async (_paths: string[]) => {}),
        clearRecentFiles: vi.fn(async () => {}),
        loadRecentFiles: vi.fn(async () => {}),
        checkForUpdates: vi.fn(async () => {}),
        openNewPane: vi.fn(async (_direction) => {}),
        handleWindowTabsAction: vi.fn(async (_action) => {}),
        toggleAssistant: vi.fn(),
        toggleMaximizedPane: vi.fn(),
        togglePenTabletMode: vi.fn(),
        openNewWhiteboard: vi.fn(async () => true),
        ...overrides,
    } satisfies Parameters<typeof registerTabsMenuBindings>[1];
}

// Menu events and the workspace command each one must run.
const MENU_COMMANDS = [
    ['documentMenu', 'onMenuSave', 'handleSave'],
    ['documentMenu', 'onMenuSaveAs', 'handleSaveAs'],
    ['documentMenu', 'onMenuUndo', 'handleUndo'],
    ['documentMenu', 'onMenuZoomIn', 'handleZoomIn'],
    ['documentMenu', 'onMenuViewModeFacing', 'handleViewModeFacing'],
    ['documentMenu', 'onMenuNavigateBack', 'handleNavigateBack'],
    ['documentMenu', 'onMenuNavigateForward', 'handleNavigateForward'],
    ['documentMenu', 'onMenuRotateCw', 'handleRotateCw'],
    ['djvu', 'onMenuConvertToPdf', 'handleConvertToPdf'],
] as const;

function createRegistryMenuApi() {
    const callbacks = new Map<string, () => void>();
    const platformApi = createElectronPlatformApiFixture();
    let externalPaths: Parameters<typeof platformApi.documentMenu.onMenuOpenExternalPaths>[0] | undefined;
    let recentFile: Parameters<typeof platformApi.documentMenu.onMenuOpenRecentFile>[0] | undefined;
    const documentMenu = platformApi.documentMenu;
    const djvu = platformApi.djvu;

    for (const [source, register, commandName] of MENU_COMMANDS) {
        Object.defineProperty(source === 'djvu' ? djvu : documentMenu, register, {
            configurable: true,
            value: vi.fn((callback: () => void) => {
                callbacks.set(commandName, callback);
                return () => {
                    callbacks.delete(commandName);
                };
            }),
        });
    }

    documentMenu.onMenuOpenExternalPaths = (callback) => {
        externalPaths = callback;
        return () => {
            externalPaths = undefined;
        };
    };
    documentMenu.onMenuOpenRecentFile = (callback) => {
        recentFile = callback;
        return () => {
            recentFile = undefined;
        };
    };
    return {
        emitExternalPaths: (paths: string[]) => externalPaths?.(paths.map(requireDocumentRef)),
        emitRecentFile: (path: string) => recentFile?.(requireDocumentRef(path)),
        api: {
            documentMenu,
            settings: platformApi.settings,
            updates: platformApi.updates,
            djvu,
            windowTabs: platformApi.windowTabs,
        } satisfies Parameters<typeof registerTabsMenuBindings>[0],
        emit(commandName: string) {
            callbacks.get(commandName)?.();
        },
    };
}

describe('registerTabsMenuBindings', () => {
    const registeredCleanups: Array<() => void> = [];
    const registerBindings = (...args: Parameters<typeof registerTabsMenuBindings>) => {
        const cleanups = registerTabsMenuBindings(...args);
        registeredCleanups.push(...cleanups);
        return cleanups;
    };
    afterEach(() => {
        for (const cleanup of registeredCleanups.splice(0)) {
            cleanup();
        }
    });

    it.each([true, false])('routes menu commands only while the shell is active (initially %s)', async (isActive) => {
        const workspaceCommands = createWorkspaceExposeFixture({ hasPdf: true });
        const shellActive = ref(isActive);
        const deps = createDeps({
            isActive: shellActive,
            activeWorkspace: ref<IWorkspaceExpose | null>(workspaceCommands),
        });
        const menuApi = createRegistryMenuApi();

        registerBindings(menuApi.api, deps);
        for (const [, , commandName] of MENU_COMMANDS) {
            menuApi.emit(commandName);
            await flushMicrotasks();

            expect(workspaceCommands[commandName], commandName).toHaveBeenCalledTimes(Number(isActive));
        }
        shellActive.value = !isActive;
        for (const [, , commandName] of MENU_COMMANDS) {
            menuApi.emit(commandName);
            await flushMicrotasks();
            expect(workspaceCommands[commandName], commandName).toHaveBeenCalledTimes(1);
        }
    });

    it('shares from the active workspace without saving, and disconnects the menu when the shell closes', () => {
        const first = createWorkspaceExposeFixture();
        const second = createWorkspaceExposeFixture();
        const shellActive = ref(true);
        const deps = createDeps({ isActive: shellActive, activeWorkspace: shallowRef<IWorkspaceExpose | null>(first) });
        const cleanups = registerBindings(createRegistryMenuApi().api, deps);
        const scope = effectScope();
        registeredCleanups.push(() => scope.stop());
        const close = vi.fn();
        const { sharePdfItems } = scope.run(() => useBrowserMenuItems(close))!;
        expect(sharePdfItems(undefined)).toEqual([]);
        expect(sharePdfItems('disabled')[0]?.disabled).toBe(true);
        expect(sharePdfItems('sharing')[0]).toMatchObject({ disabled: true, loading: true });
        const [share] = sharePdfItems('ready');
        expect(share?.disabled).toBe(false);
        deps.activeWorkspace.value = second;
        share?.onSelect();
        expect(close).toHaveBeenCalledOnce();
        expect(first.handleSharePdf).not.toHaveBeenCalled();
        expect(second.handleSharePdf).toHaveBeenCalledOnce();
        expect(second.handleSave).not.toHaveBeenCalled();
        expect(second.handleSaveAs).not.toHaveBeenCalled();
        shellActive.value = false;
        share?.onSelect();
        expect(second.handleSharePdf).toHaveBeenCalledOnce();
        for (const cleanup of cleanups) {
            cleanup();
        }
        shellActive.value = true;
        share?.onSelect();
        expect(second.handleSharePdf).toHaveBeenCalledOnce();
    });

    it('keeps the queue flowing after a failed document-open request', async () => {
        const openPathInAppropriateTab = vi
            .fn(async (_path: string) => true)
            .mockRejectedValueOnce(new Error('boom'))
            .mockResolvedValueOnce(true);
        const deps = createDeps({ openPathInAppropriateTab });
        const menuApi = createRegistryMenuApi();

        registerBindings(menuApi.api, deps);

        menuApi.emitRecentFile('/docs/first.pdf');
        await flushMicrotasks();
        menuApi.emitRecentFile('/docs/second.pdf');
        await flushMicrotasks();

        expect(openPathInAppropriateTab).toHaveBeenCalledTimes(2);
        expect(openPathInAppropriateTab).toHaveBeenNthCalledWith(1, '/docs/first.pdf');
        expect(openPathInAppropriateTab).toHaveBeenNthCalledWith(2, '/docs/second.pdf');
    });

    it.each([false, true])('opens queued external PDFs only after startup restore (disposed: %s)', async (disposed) => {
        const restore = Promise.withResolvers<void>();
        const deps = createDeps();
        const menuApi = createRegistryMenuApi();
        const cleanups = registerBindings(menuApi.api, deps, restore.promise);

        menuApi.emitExternalPaths(['/docs/shared.pdf']);
        await flushMicrotasks();
        expect(deps.openPathsInAppropriateTab).not.toHaveBeenCalled();

        if (disposed) {
            for (const cleanup of cleanups) {
                cleanup();
            }
        }
        restore.resolve();
        await flushMicrotasks();

        if (disposed) {
            expect(deps.openPathsInAppropriateTab).not.toHaveBeenCalled();
        } else {
            expect(deps.openPathsInAppropriateTab).toHaveBeenCalledExactlyOnceWith(['/docs/shared.pdf']);
        }
    });
});

const shell = vi.hoisted(() => ({ showItemInFolder: vi.fn() }));
const platform = createElectronPlatformApiFixture({ documentWindow: shell });
vi.mock('@app/utils/platform', () => ({ getPlatformAPI: () => platform, hasElectronAPI: () => true }));
afterEach(() => {
    vi.unstubAllGlobals();
});
describe('#1608 tab shell action feedback', () => {
    it.each([{ kind: 'copy-path' }, { kind: 'reveal-in-folder' }] as const)('reports $kind failure', async ({ kind }) => {
        const messages: string[] = [];
        vi.stubGlobal('useToast', () => ({
            add: (notice: { title: string; description?: string }) => {
                messages.push([notice.title, notice.description].filter(Boolean).join(' '));
            },
        }));
        const failure = new Error(kind === 'copy-path' ? 'Clipboard permission denied' : 'File manager unavailable');
        shell.showItemInFolder.mockRejectedValue(failure);
        vi.stubGlobal('navigator', {
            clipboard: {
                writeText: async () => {
                    throw failure;
                },
            },
        });
        const tabs = useAppShellDirectionalTabs(
            cast<Parameters<typeof useAppShellDirectionalTabs>[0]>({
                activePaneId: ref('pane-1'),
                panes: ref([]),
                tabs: ref([{ id: 'tab-1' }]),
                documentSessionsByTabId: shallowRef({ 'tab-1': { snapshot: ref({ identity: { originalPath: '/docs/a.pdf' } }) } }),
                isTabTransitionBusy: computed(() => false),
                getPaneById: () => ({ paneId: 'pane-1' }),
                activatePane: () => {},
                activateTab: () => {},
            }),
        );
        await tabs.handleTabContextCommand('pane-1', 'tab-1', { kind });
        expect(messages.join(' '), 'I1: clipboard/shell rejection must reach the user').toMatch(
            kind === 'copy-path' ? /cop|clipboard/i : /folder|reveal/i,
        );
    });

    it('keeps the layout on picker cancellation and opens the selected file in the requested split', async () => {
        vi.stubGlobal('useToast', () => ({ add: vi.fn() }));
        const target = {
            kind: 'pdf',
            originalPath: requireDocumentRef('/docs/reference.pdf'),
            workingPath: requireDocumentRef('/working/reference.pdf'),
        } as const;
        const pick = vi.spyOn(platform.documentPicker, 'openDocumentDialog').mockResolvedValueOnce(null).mockResolvedValueOnce(target);
        const splitPane = vi.fn(() => 'pane-new');
        const handleOpenInNewTab = vi.fn(async () => true);
        const directional = useAppShellDirectionalTabs(
            cast<Parameters<typeof useAppShellDirectionalTabs>[0]>({
                isTabTransitionBusy: computed(() => false),
                getPaneById: () => ({ paneId: 'pane-source' }),
                changeWorkspaceLayout: async (change: (fence: () => Promise<void>) => Promise<void>) => change(async () => undefined),
                enqueueTabTransition: async <T>(task: () => Promise<T>) => task(),
                splitPane,
                handleOpenInNewTab,
            }),
        );
        try {
            await directional.performPaneAction('pane-source', { kind: 'file', direction: 'up' });
            expect(splitPane).not.toHaveBeenCalled();
            expect(handleOpenInNewTab).not.toHaveBeenCalled();
            await directional.performPaneAction('pane-source', { kind: 'file', direction: 'up' });
            expect(splitPane).toHaveBeenCalledWith('pane-source', 'up');
            expect(handleOpenInNewTab).toHaveBeenCalledWith(target, 'pane-new');
        } finally {
            pick.mockRestore();
        }
    });

    it('blocks cross-pane and cross-window moves for busy Start tabs while keeping idle moves and explicit close working', async () => {
        vi.stubGlobal('useToast', () => ({ add: vi.fn() }));
        const busyTabIds = ref(new Set<string>(['tab-combine']));
        const paneLeft = { paneId: 'pane-left', tabIds: ['tab-combine'], activeTabId: 'tab-combine' };
        const paneRight = { paneId: 'pane-right', tabIds: ['tab-doc'], activeTabId: 'tab-doc' };
        const panes = ref([paneLeft, paneRight]);
        const moveTabToPane = vi.fn(() => true);
        const moveTabToNewWindow = vi.fn(async () => undefined);
        const moveTabToWindow = vi.fn(async () => undefined);
        const handleCloseTab = vi.fn(async () => undefined);
        const directional = useAppShellDirectionalTabs(
            cast<Parameters<typeof useAppShellDirectionalTabs>[0]>({
                activePaneId: ref('pane-left'),
                panes,
                stagedTabIds: ref([]),
                changeWorkspaceLayout: async (change: (fence: () => Promise<void>) => Promise<void>) => change(async () => undefined),
                tabs: ref([{ id: 'tab-combine' }, { id: 'tab-doc' }]),
                documentSessionsByTabId: shallowRef({}),
                isTabTransitionBusy: computed(() => false),
                getPaneById: (paneId: string | null | undefined) => panes.value.find((pane) => pane.paneId === paneId) ?? null,
                getPaneByTabId: (tabId: string) => panes.value.find((pane) => pane.tabIds.includes(tabId)),
                moveTabToPane,
                activatePane: vi.fn(),
                activateTab: vi.fn(),
                isSingletonPlaceholderCloseBlocked: () => false,
                isTabStartBusy: (tabId: string) => busyTabIds.value.has(tabId),
                enqueueTabTransition: async <T>(task: () => Promise<T>) => task(),
                moveTabToNewWindow,
                moveTabToWindow,
                handleCloseTab,
            }),
        );

        expect(directional.tabContextAvailabilityByPane.value['pane-left']).toMatchObject({
            canClose: true,
            canMoveToNewWindow: false,
            canMoveToWindow: false,
        });

        await directional.performPaneAction('pane-right', { kind: 'move', tabId: 'tab-combine' });
        await directional.handleTabContextCommand('pane-left', 'tab-combine', { kind: 'move-to-new-window' });
        await directional.handleTabContextCommand('pane-left', 'tab-combine', { kind: 'move-to-window', targetWindowId: 2 });
        await flushMicrotasks();
        expect(moveTabToPane).not.toHaveBeenCalled();
        expect(moveTabToNewWindow).not.toHaveBeenCalled();
        expect(moveTabToWindow).not.toHaveBeenCalled();

        await directional.handleTabContextCommand('pane-left', 'tab-combine', { kind: 'close-tab' });
        expect(handleCloseTab).toHaveBeenCalledWith('pane-left', 'tab-combine');

        busyTabIds.value = new Set();
        expect(directional.tabContextAvailabilityByPane.value['pane-left']).toMatchObject({
            canMoveToNewWindow: true,
            canMoveToWindow: true,
        });
        await directional.performPaneAction('pane-right', { kind: 'move', tabId: 'tab-combine' });
        await flushMicrotasks();
        expect(moveTabToPane).toHaveBeenCalledWith('tab-combine', 'pane-right', true, undefined);
    });
});
