import type { BaseWindow, MenuItemConstructorOptions } from 'electron';
import { app, BrowserWindow, Menu } from 'electron';
import { countBy, sortBy } from 'es-toolkit/array';
import { basename } from 'path';
import { parseDocumentRef } from '@contracts/documentRef';
import type { TTabId, TWindowTabsAction } from '@contracts/windowTabs';
import { WINDOW_TABS_PLATFORM_FEATURE, type IWindowTabsEventMap } from '@contracts/windowTabsPlatformFeature';
import type { IUpdatesEventMap } from '@contracts/updatesPlatformFeature';
import type { IApplicationMenuDocumentState } from '@contracts/electronApiDocuments';
import { DOCUMENT_MENU_PLATFORM_FEATURE, type IDocumentMenuEventMap as IDocumentsEventMap } from '@contracts/documentsPlatformFeature';
import { config } from '@electron/config';
import { createLogger } from '@electron/utils/createLogger';
import { getRecentFilesSync } from '@electron/recentFiles';
import { te } from '@electron/te';
import { CORE_IPC_EVENT_CHANNELS, type ICoreEventMap } from '@electron/platform-ipc/coreContract';
import { getAllRegisteredAppWindows, getWindowByIdFromRegistry } from '@electron/window/registry';
import { onWindowClosed } from '@electron/window/onWindowClosed';
import { getErrorMessage } from '@electron/utils/error';

const logger = createLogger('menu');
const DOCUMENTS_EVENT_CHANNELS = DOCUMENT_MENU_PLATFORM_FEATURE.eventChannels;
const MENU_REBUILD_DEBOUNCE_MS = 40;
type TResolvedApplicationMenuDocumentState = Required<IApplicationMenuDocumentState>;

const EMPTY_MENU_DOCUMENT_STATE: TResolvedApplicationMenuDocumentState = {
    hasDocument: false,
    interactive: false,
    canSave: false,
    supportsSaveAs: false,
    canSaveAs: false,
    supportsRepairSave: false,
    canRepairSave: false,
    supportsOptimizePdf: false,
    canOptimizePdf: false,
    supportsPrint: false,
    canPrint: false,
    supportsExportDocx: false,
    canExportDocx: false,
    isExportingDocx: false,
    supportsRasterExport: false,
    canExportRaster: false,
    canUndo: false,
    canRedo: false,
    canNavigateBack: false,
    canNavigateForward: false,
    supportsPdfMutation: false,
    canMutatePages: false,
    selectedPageCount: 0,
    totalPages: 0,
    canOpenOcr: false,
    canOpenScanCleanup: false,
    supportsTextReview: false,
    showTextReview: false,
    supportsContinuousScroll: false,
    canContinuousScroll: false,
    continuousScroll: false,
    supportsViewMode: false,
    viewMode: 'single',
    supportsViewRotation: false,
    viewRotation: 0,
    isActualSizeActive: false,
    isFitWidthActive: false,
    isFitHeightActive: false,
    canToggleAssistant: false,
    canCreatePane: true,
    canMaximizePane: false,
    isPaneMaximized: false,
    penTabletMode: false,
    canCloseTab: false,
    canTransferActiveTab: false,
};

const menuDocumentStateByWindow = new Map<number, TResolvedApplicationMenuDocumentState>();
const menuTabCountByWindow = new Map<number, number>();
const trackedWindowIds = new Set<number>();
let listenersRegistered = false;
let menuInitialized = false;
let menuRebuildTimer: ReturnType<typeof setTimeout> | null = null;

type TNativeMenuEventMap = IDocumentsEventMap &
    IUpdatesEventMap &
    IWindowTabsEventMap &
    Pick<ICoreEventMap, typeof CORE_IPC_EVENT_CHANNELS.menuCheckForUpdates>;
type TNativeMenuChannel = Extract<keyof TNativeMenuEventMap, string>;
type TNativeMenuArgs<TChannel extends TNativeMenuChannel> = TNativeMenuEventMap[TChannel] extends undefined
    ? []
    : [TNativeMenuEventMap[TChannel]];

interface IWindowMenuActionOptions<TChannel extends TNativeMenuChannel = TNativeMenuChannel> {
    label: string;
    channel: TChannel;
    accelerator?: string;
    enabled?: boolean;
    args?: TNativeMenuArgs<TChannel>;
    id?: string;
}

interface ITextAwareWindowMenuActionOptions<
    TChannel extends TNativeMenuChannel = TNativeMenuChannel,
> extends IWindowMenuActionOptions<TChannel> {
    nativeEditCommand: 'undo' | 'redo';
}

const TEXT_EDITING_FOCUS_SCRIPT = `
(() => {
    const element = document.activeElement;
    if (!(element instanceof HTMLElement)) {
        return false;
    }
    return element.isContentEditable
        || Boolean(element.closest('[contenteditable="true"], [contenteditable=""]'))
        || element instanceof HTMLInputElement
        || element instanceof HTMLTextAreaElement;
})()
`;
const OPEN_ACKNOWLEDGEMENTS_PAGE_SCRIPT = `
(() => {
    window.history.pushState({}, '', '/about');
    window.dispatchEvent(new PopStateEvent('popstate'));
})()
`;

function getFocusedAppWindow() {
    const focusedWindow = BrowserWindow.getFocusedWindow();
    if (focusedWindow && !focusedWindow.isDestroyed()) {
        return focusedWindow;
    }

    const windows = getAllRegisteredAppWindows();
    return windows[0] ?? null;
}

function getAppName() {
    return te('app.title');
}

function resolveWindowFromMenuContext(window: BaseWindow | undefined) {
    if (window instanceof BrowserWindow && !window.isDestroyed()) {
        return window;
    }

    return getFocusedAppWindow();
}

function getWindowDocumentState(window: BrowserWindow | null) {
    return window ? (menuDocumentStateByWindow.get(window.id) ?? EMPTY_MENU_DOCUMENT_STATE) : EMPTY_MENU_DOCUMENT_STATE;
}

function getWindowTabCount(window: BrowserWindow | null) {
    if (!window) {
        return 0;
    }

    return menuTabCountByWindow.get(window.id) ?? 0;
}

function getWindowDisplayLabel(window: BrowserWindow, duplicateCountByTitle: Record<string, number>) {
    const title = (window.getTitle() || te('app.title')).trim() || te('app.title');
    const duplicateCount = duplicateCountByTitle[title] ?? 0;
    if (duplicateCount <= 1) {
        return title;
    }

    return `${title} (${window.id})`;
}

function getOtherWindows(sourceWindowId: number) {
    return sortBy(
        getAllRegisteredAppWindows().filter((window) => window.id !== sourceWindowId),
        [(window) => window.id],
    );
}

function buildDuplicateWindowTitleMap(windows: BrowserWindow[]) {
    return countBy(windows, (window) => (window.getTitle() || te('app.title')).trim() || te('app.title'));
}

function sendWindowTabsAction(sourceWindowId: number | null, action: TWindowTabsAction) {
    const sourceWindow =
        sourceWindowId === null ? getFocusedAppWindow() : (getWindowByIdFromRegistry(sourceWindowId) ?? getFocusedAppWindow());

    if (!sourceWindow) {
        return;
    }

    sendToWindow(sourceWindow, WINDOW_TABS_PLATFORM_FEATURE.eventChannels.onWindowAction, action);
}

function buildMoveToWindowSubmenu(sourceWindowId: number, tabId: TTabId | undefined): MenuItemConstructorOptions[] {
    return buildWindowTargetSubmenu(sourceWindowId, (window) => ({
        kind: 'move-tab-to-window',
        targetWindowId: window.id,
        ...(tabId ? { tabId } : {}),
    }));
}

function buildMergeWindowSubmenu(sourceWindowId: number): MenuItemConstructorOptions[] {
    return buildWindowTargetSubmenu(sourceWindowId, (window) => ({
        kind: 'merge-window-into',
        targetWindowId: window.id,
    }));
}

function buildWindowTargetSubmenu(
    sourceWindowId: number,
    createAction: (window: BaseWindow) => TWindowTabsAction,
): MenuItemConstructorOptions[] {
    const otherWindows = getOtherWindows(sourceWindowId);
    if (otherWindows.length === 0) {
        return [
            {
                label: te('menu.noOtherWindows'),
                enabled: false,
            },
        ];
    }

    const duplicateCounts = buildDuplicateWindowTitleMap(otherWindows);

    return otherWindows.map((window) => ({
        // Stable per action and target, so automation can choose a target window.
        id: `${createAction(window).kind}:${window.id}`,
        label: getWindowDisplayLabel(window, duplicateCounts),
        click: () => {
            sendWindowTabsAction(sourceWindowId, createAction(window));
        },
    }));
}

export function sendToWindow<TChannel extends TNativeMenuChannel>(
    window: BaseWindow | undefined | null,
    channel: TChannel,
    ...args: TNativeMenuArgs<TChannel>
) {
    if (!(window instanceof BrowserWindow) || window.isDestroyed() || window.webContents.isDestroyed()) {
        return false;
    }

    try {
        window.webContents.send(channel, ...args);
        return true;
    } catch (error) {
        const message = getErrorMessage(error);
        // Menu clicks can race with window teardown; avoid surfacing this as a main-process crash.
        logger.warn('Failed to send menu event to renderer', { channel, error: message });
        return false;
    }
}

function createWindowMenuAction<TChannel extends TNativeMenuChannel>(
    options: IWindowMenuActionOptions<TChannel>,
): MenuItemConstructorOptions {
    const { channel, enabled = true, args = [] as TNativeMenuArgs<TChannel>, ...item } = options;

    return {
        ...item,
        enabled,
        click: (_item, window) => {
            sendToWindow(resolveWindowFromMenuContext(window), channel, ...args);
        },
    };
}

async function isTextEditingFocused(window: BrowserWindow) {
    try {
        return Boolean(await window.webContents.executeJavaScript(TEXT_EDITING_FOCUS_SCRIPT, true));
    } catch (error) {
        logger.warn('Failed to inspect focused edit target', { error: getErrorMessage(error) });
        return false;
    }
}

function createTextAwareWindowMenuAction<TChannel extends TNativeMenuChannel>(
    options: ITextAwareWindowMenuActionOptions<TChannel>,
): MenuItemConstructorOptions {
    const { channel, enabled = true, args = [] as TNativeMenuArgs<TChannel>, nativeEditCommand, ...item } = options;

    return {
        ...item,
        click: (_item, window) => {
            void (async () => {
                const targetWindow = resolveWindowFromMenuContext(window);
                if (!targetWindow) {
                    return;
                }

                if (await isTextEditingFocused(targetWindow)) {
                    if (targetWindow.isDestroyed() || targetWindow.webContents.isDestroyed()) {
                        return;
                    }

                    try {
                        targetWindow.webContents[nativeEditCommand]();
                    } catch (error) {
                        logger.warn('Failed to invoke native edit command', { nativeEditCommand, error: getErrorMessage(error) });
                    }
                    return;
                }

                if (enabled) {
                    sendToWindow(targetWindow, channel, ...args);
                }
            })().catch((error) => logger.warn('Failed to handle menu action', { channel, error: getErrorMessage(error) }));
        },
    };
}

function buildRecentFilesSubmenu(): MenuItemConstructorOptions[] {
    const recentFiles = getRecentFilesSync();

    if (recentFiles.length === 0) {
        return [
            {
                label: te('menu.noRecentFiles'),
                enabled: false,
            },
        ];
    }

    const fileItems: MenuItemConstructorOptions[] = recentFiles.map((filePath) => ({
        label: basename(filePath),
        click: (_, window) => {
            const documentRef = parseDocumentRef(filePath);
            if (documentRef === null) {
                return;
            }
            sendToWindow(resolveWindowFromMenuContext(window), DOCUMENTS_EVENT_CHANNELS.onMenuOpenRecentFile, documentRef);
        },
    }));

    return [
        ...fileItems,
        { type: 'separator' },
        {
            label: te('menu.clearRecentFiles'),
            click: (_, window) => {
                sendToWindow(resolveWindowFromMenuContext(window), DOCUMENTS_EVENT_CHANNELS.onMenuClearRecentFiles);
            },
        },
    ];
}

function getFileMenu(state: TResolvedApplicationMenuDocumentState): MenuItemConstructorOptions {
    const maintenance: MenuItemConstructorOptions[] = [];
    if (state.supportsRepairSave) {
        maintenance.push(
            createWindowMenuAction({
                label: te('menu.repairAndSave'),
                enabled: state.canRepairSave,
                channel: DOCUMENTS_EVENT_CHANNELS.onMenuRepairSave,
            }),
        );
    }
    if (state.supportsOptimizePdf) {
        maintenance.push(
            createWindowMenuAction({
                id: 'optimize-pdf',
                label: te('menu.optimizePdfForInteraction'),
                enabled: state.canOptimizePdf,
                channel: DOCUMENTS_EVENT_CHANNELS.onMenuOptimizePdfForInteraction,
            }),
        );
    }

    return {
        label: te('menu.file'),
        submenu: [
            createWindowMenuAction({
                label: te('menu.openFile'),
                accelerator: 'CmdOrCtrl+O',
                channel: DOCUMENTS_EVENT_CHANNELS.onMenuOpenPdf,
            }),
            {
                label: te('menu.openRecent'),
                submenu: buildRecentFilesSubmenu(),
            },
            { type: 'separator' },
            createWindowMenuAction({
                label: te('menu.save'),
                accelerator: 'CmdOrCtrl+S',
                enabled: state.canSave,
                channel: DOCUMENTS_EVENT_CHANNELS.onMenuSave,
            }),
            ...(state.supportsSaveAs
                ? [
                      createWindowMenuAction({
                          label: te('menu.saveAs'),
                          accelerator: 'CmdOrCtrl+Shift+S',
                          enabled: state.canSaveAs,
                          channel: DOCUMENTS_EVENT_CHANNELS.onMenuSaveAs,
                      }),
                  ]
                : []),
            ...(state.supportsPrint
                ? [
                      createWindowMenuAction({
                          label: te('menu.print'),
                          accelerator: 'CmdOrCtrl+P',
                          enabled: state.canPrint,
                          channel: DOCUMENTS_EVENT_CHANNELS.onMenuPrint,
                      }),
                      createWindowMenuAction({
                          label: te('menu.printCurrentPage'),
                          enabled: state.canPrint,
                          channel: DOCUMENTS_EVENT_CHANNELS.onMenuPrintCurrentPage,
                      }),
                  ]
                : []),
            ...(state.supportsExportDocx || state.supportsRasterExport ? [{ type: 'separator' as const }] : []),
            ...(state.supportsExportDocx
                ? [
                      createWindowMenuAction({
                          label: state.isExportingDocx ? te('toolbar.cancelDocxExport') : te('menu.exportDocx'),
                          accelerator: 'CmdOrCtrl+Shift+E',
                          enabled: state.canExportDocx,
                          channel: DOCUMENTS_EVENT_CHANNELS.onMenuExportDocx,
                      }),
                  ]
                : []),
            ...(state.supportsRasterExport
                ? [
                      {
                          label: te('menu.exportRaster'),
                          submenu: [
                              createWindowMenuAction({
                                  label: te('menu.exportImages'),
                                  enabled: state.canExportRaster,
                                  channel: DOCUMENTS_EVENT_CHANNELS.onMenuExportImages,
                              }),
                              createWindowMenuAction({
                                  label: te('menu.exportMultiPageTiff'),
                                  enabled: state.canExportRaster,
                                  channel: DOCUMENTS_EVENT_CHANNELS.onMenuExportMultiPageTiff,
                              }),
                          ],
                      },
                  ]
                : []),
            ...(maintenance.length ? [{ label: te('menu.pdfMaintenance'), submenu: maintenance }] : []),
            { type: 'separator' },
            createWindowMenuAction({
                label: te('menu.newTab'),
                accelerator: 'CmdOrCtrl+T',
                channel: WINDOW_TABS_PLATFORM_FEATURE.eventChannels.onMenuNewTab,
            }),
            createWindowMenuAction({
                label: te('menu.closeTab'),
                accelerator: 'CmdOrCtrl+W',
                enabled: state.canCloseTab,
                channel: WINDOW_TABS_PLATFORM_FEATURE.eventChannels.onMenuCloseTab,
            }),
            ...(config.isMac
                ? []
                : [
                      { type: 'separator' as const },
                      {
                          label: te('menu.quit'),
                          accelerator: 'CmdOrCtrl+Q',
                          click: () => {
                              app.quit();
                          },
                      },
                  ]),
        ],
    };
}

function getEditMenu(state: TResolvedApplicationMenuDocumentState): MenuItemConstructorOptions {
    return {
        label: te('menu.edit'),
        submenu: [
            createTextAwareWindowMenuAction({
                label: te('menu.undo'),
                accelerator: 'CmdOrCtrl+Z',
                enabled: state.canUndo,
                channel: DOCUMENTS_EVENT_CHANNELS.onMenuUndo,
                nativeEditCommand: 'undo',
            }),
            createTextAwareWindowMenuAction({
                label: te('menu.redo'),
                accelerator: config.isMac ? 'Cmd+Shift+Z' : 'Ctrl+Y',
                enabled: state.canRedo,
                channel: DOCUMENTS_EVENT_CHANNELS.onMenuRedo,
                nativeEditCommand: 'redo',
            }),
            { type: 'separator' },
            { role: 'cut' },
            { role: 'copy' },
            { role: 'paste' },
            {
                label: te('menu.selectAll'),
                accelerator: 'CmdOrCtrl+A',
                click: (_item, window) => {
                    const targetWindow = resolveWindowFromMenuContext(window);
                    if (!targetWindow || targetWindow.isDestroyed() || targetWindow.webContents.isDestroyed()) {
                        return;
                    }
                    try {
                        // Keyboard events share the following typing's input queue.
                        // A renderer IPC message can be overtaken by that queue.
                        targetWindow.webContents.sendInputEvent({
                            type: 'keyDown',
                            keyCode: 'A',
                            modifiers: [config.isMac ? 'meta' : 'control'],
                        });
                    } catch (error) {
                        logger.warn('Failed to handle Select All', { error: getErrorMessage(error) });
                    }
                },
            },
            { type: 'separator' },
            createWindowMenuAction({
                label: te('menu.find'),
                accelerator: 'CmdOrCtrl+F',
                enabled: state.interactive,
                channel: DOCUMENTS_EVENT_CHANNELS.onMenuFind,
            }),
        ],
    };
}

function getPagesMenu(state: TResolvedApplicationMenuDocumentState): MenuItemConstructorOptions {
    const canOperateOnSelection = state.canMutatePages && state.selectedPageCount > 0;
    return {
        label: te('menu.pages'),
        submenu: [
            createWindowMenuAction({
                label: te('menu.insertPages'),
                enabled: state.canMutatePages,
                channel: DOCUMENTS_EVENT_CHANNELS.onMenuInsertPages,
            }),
            createWindowMenuAction({
                label: te('menu.rotateClockwise'),
                enabled: canOperateOnSelection,
                channel: DOCUMENTS_EVENT_CHANNELS.onMenuRotateCw,
                id: 'rotate-pages-clockwise',
            }),
            createWindowMenuAction({
                label: te('menu.rotateCounterclockwise'),
                enabled: canOperateOnSelection,
                channel: DOCUMENTS_EVENT_CHANNELS.onMenuRotateCcw,
            }),
            createWindowMenuAction({
                id: 'crop',
                label: te('toolbar.crop'),
                enabled: state.canMutatePages,
                channel: DOCUMENTS_EVENT_CHANNELS.onMenuCrop,
            }),
            createWindowMenuAction({
                id: 'number-pages',
                label: te('pageNumbering.numberPages'),
                enabled: state.canMutatePages,
                channel: DOCUMENTS_EVENT_CHANNELS.onMenuNumberPages,
            }),
            { type: 'separator' },
            createWindowMenuAction({
                label: te('menu.extractSelectedPages'),
                enabled: canOperateOnSelection,
                channel: DOCUMENTS_EVENT_CHANNELS.onMenuExtractPages,
            }),
            { type: 'separator' },
            createWindowMenuAction({
                label: te('menu.deleteSelectedPages'),
                enabled: canOperateOnSelection && state.selectedPageCount < state.totalPages,
                channel: DOCUMENTS_EVENT_CHANNELS.onMenuDeletePages,
            }),
        ],
    };
}

function getAnnotateMenu(state: TResolvedApplicationMenuDocumentState): MenuItemConstructorOptions {
    return {
        label: te('mobile.annotate'),
        submenu: [
            createWindowMenuAction({
                id: 'annotations',
                label: te('toolbar.annotations'),
                enabled: state.interactive,
                channel: DOCUMENTS_EVENT_CHANNELS.onMenuOpenAnnotations,
            }),
            { type: 'separator' },
            createWindowMenuAction({
                label: te('menu.insertImageFromFile'),
                accelerator: 'CmdOrCtrl+Shift+I',
                enabled: state.canMutatePages,
                channel: DOCUMENTS_EVENT_CHANNELS.onMenuInsertImageFromFile,
            }),
            createWindowMenuAction({
                label: te('menu.pasteImageFromClipboard'),
                accelerator: 'CmdOrCtrl+Shift+V',
                enabled: state.canMutatePages,
                channel: DOCUMENTS_EVENT_CHANNELS.onMenuPasteImageFromClipboard,
            }),
        ],
    };
}

function getScanMenu(state: TResolvedApplicationMenuDocumentState): MenuItemConstructorOptions {
    return {
        // Electron parses a single ampersand as a Windows/Linux mnemonic.
        label: config.isMac ? te('toolbar.scanAndOcr') : te('toolbar.scanAndOcr').replaceAll('&', '&&'),
        submenu: [
            createWindowMenuAction({
                id: 'scan-cleanup',
                label: te('toolbar.cleanUpScan'),
                enabled: state.canOpenScanCleanup,
                channel: DOCUMENTS_EVENT_CHANNELS.onMenuOpenScanCleanup,
            }),
            createWindowMenuAction({
                id: 'ocr',
                label: te('toolbar.recognizeText'),
                enabled: state.canOpenOcr,
                channel: DOCUMENTS_EVENT_CHANNELS.onMenuOpenOcr,
            }),
            {
                ...createWindowMenuAction({
                    id: 'text-review',
                    label: te('toolbar.reviewText'),
                    enabled: state.interactive && state.supportsTextReview,
                    channel: DOCUMENTS_EVENT_CHANNELS.onMenuToggleTextReview,
                }),
                type: 'checkbox',
                checked: state.showTextReview,
            },
        ],
    };
}

function getViewMenu(state: TResolvedApplicationMenuDocumentState): MenuItemConstructorOptions {
    const documentActionsEnabled = state.interactive;
    return {
        label: te('menu.view'),
        submenu: [
            createWindowMenuAction({
                label: te('menu.zoomIn'),
                accelerator: 'CmdOrCtrl+=',
                enabled: documentActionsEnabled,
                channel: DOCUMENTS_EVENT_CHANNELS.onMenuZoomIn,
            }),
            createWindowMenuAction({
                label: te('menu.zoomOut'),
                accelerator: 'CmdOrCtrl+-',
                enabled: documentActionsEnabled,
                channel: DOCUMENTS_EVENT_CHANNELS.onMenuZoomOut,
            }),
            { type: 'separator' },
            {
                ...createWindowMenuAction({
                    label: te('menu.actualSize'),
                    accelerator: 'CmdOrCtrl+0',
                    enabled: documentActionsEnabled,
                    channel: DOCUMENTS_EVENT_CHANNELS.onMenuActualSize,
                }),
                type: 'radio',
                checked: state.isActualSizeActive,
            },
            {
                ...createWindowMenuAction({
                    label: te('menu.fitWidth'),
                    accelerator: 'CmdOrCtrl+1',
                    enabled: documentActionsEnabled,
                    channel: DOCUMENTS_EVENT_CHANNELS.onMenuFitWidth,
                }),
                type: 'radio',
                checked: state.isFitWidthActive,
            },
            {
                ...createWindowMenuAction({
                    label: te('menu.fitHeight'),
                    accelerator: 'CmdOrCtrl+2',
                    enabled: documentActionsEnabled,
                    channel: DOCUMENTS_EVENT_CHANNELS.onMenuFitHeight,
                }),
                type: 'radio',
                checked: state.isFitHeightActive,
            },
            ...(state.supportsContinuousScroll
                ? [
                      { type: 'separator' as const },
                      {
                          ...createWindowMenuAction({
                              label: te('zoom.continuousScroll'),
                              enabled: state.canContinuousScroll,
                              channel: DOCUMENTS_EVENT_CHANNELS.onMenuToggleContinuousScroll,
                          }),
                          type: 'checkbox' as const,
                          checked: state.continuousScroll,
                      },
                  ]
                : []),
            ...(state.supportsViewMode
                ? [
                      { type: 'separator' as const },
                      {
                          ...createWindowMenuAction({
                              label: te('menu.singlePage'),
                              enabled: documentActionsEnabled,
                              channel: DOCUMENTS_EVENT_CHANNELS.onMenuViewModeSingle,
                          }),
                          type: 'radio' as const,
                          checked: state.viewMode === 'single',
                      },
                      {
                          ...createWindowMenuAction({
                              label: te('menu.facingPages'),
                              enabled: documentActionsEnabled,
                              channel: DOCUMENTS_EVENT_CHANNELS.onMenuViewModeFacing,
                          }),
                          type: 'radio' as const,
                          checked: state.viewMode === 'facing',
                      },
                      {
                          ...createWindowMenuAction({
                              label: te('menu.facingWithFirstSingle'),
                              enabled: documentActionsEnabled,
                              channel: DOCUMENTS_EVENT_CHANNELS.onMenuViewModeFacingFirstSingle,
                          }),
                          type: 'radio' as const,
                          checked: state.viewMode === 'facing-first-single',
                      },
                  ]
                : []),
            ...(state.supportsViewRotation
                ? [
                      { type: 'separator' as const },
                      createWindowMenuAction({
                          label: te('menu.rotateViewClockwise'),
                          enabled: documentActionsEnabled,
                          channel: DOCUMENTS_EVENT_CHANNELS.onMenuViewRotationCw,
                          id: 'rotate-view-clockwise',
                      }),
                      createWindowMenuAction({
                          label: te('menu.rotateViewCounterclockwise'),
                          enabled: documentActionsEnabled,
                          channel: DOCUMENTS_EVENT_CHANNELS.onMenuViewRotationCcw,
                          id: 'rotate-view-counterclockwise',
                      }),
                  ]
                : []),
            { type: 'separator' },
            createWindowMenuAction({
                label: te('menu.navigateBack'),
                accelerator: config.isMac ? 'Cmd+[' : 'Alt+Left',
                enabled: documentActionsEnabled && state.canNavigateBack,
                channel: DOCUMENTS_EVENT_CHANNELS.onMenuNavigateBack,
                id: 'navigate-back',
            }),
            createWindowMenuAction({
                label: te('menu.navigateForward'),
                accelerator: config.isMac ? 'Cmd+]' : 'Alt+Right',
                enabled: documentActionsEnabled && state.canNavigateForward,
                channel: DOCUMENTS_EVENT_CHANNELS.onMenuNavigateForward,
                id: 'navigate-forward',
            }),
            ...(state.supportsPdfMutation
                ? [
                      { type: 'separator' as const },
                      createWindowMenuAction({
                          id: 'capture-region',
                          label: te('toolbar.captureRegion'),
                          enabled: documentActionsEnabled,
                          channel: DOCUMENTS_EVENT_CHANNELS.onMenuCaptureRegion,
                      }),
                  ]
                : []),
            ...(state.canToggleAssistant
                ? [
                      { type: 'separator' as const },
                      createWindowMenuAction({
                          label: te('menu.assistant'),
                          accelerator: 'CmdOrCtrl+Shift+A',
                          channel: DOCUMENTS_EVENT_CHANNELS.onMenuToggleAssistant,
                      }),
                  ]
                : []),
            { type: 'separator' },
            createWindowMenuAction({
                label: te('menu.newPaneRight'),
                channel: WINDOW_TABS_PLATFORM_FEATURE.eventChannels.onMenuSplitEditor,
                accelerator: 'CmdOrCtrl+\\',
                enabled: state.canCreatePane,
                args: ['right'],
                id: 'new-pane-right',
            }),
            createWindowMenuAction({
                label: te('menu.newPaneDown'),
                channel: WINDOW_TABS_PLATFORM_FEATURE.eventChannels.onMenuSplitEditor,
                enabled: state.canCreatePane,
                args: ['down'],
                id: 'new-pane-down',
            }),
            {
                ...createWindowMenuAction({
                    label: te('menu.maximizePane'),
                    channel: DOCUMENTS_EVENT_CHANNELS.onMenuToggleMaximizePane,
                    accelerator: 'CmdOrCtrl+Shift+Enter',
                    enabled: state.canMaximizePane,
                    id: 'maximize-pane',
                }),
                type: 'checkbox',
                checked: state.isPaneMaximized,
            },
            { type: 'separator' },
            {
                ...createWindowMenuAction({
                    label: te('annotations.penTabletMode'),
                    channel: DOCUMENTS_EVENT_CHANNELS.onMenuTogglePenTabletMode,
                    accelerator: 'CmdOrCtrl+Shift+D',
                    id: 'pen-tablet-mode',
                }),
                type: 'checkbox',
                checked: state.penTabletMode,
            },
            createWindowMenuAction({
                label: te('menu.newWhiteboard'),
                channel: DOCUMENTS_EVENT_CHANNELS.onMenuNewWhiteboard,
                accelerator: 'CmdOrCtrl+Shift+B',
                id: 'new-whiteboard',
            }),
            { type: 'separator' },
            { role: 'toggleDevTools' },
        ],
    };
}

function getWindowMenu(activeWindow: BrowserWindow | null, state: TResolvedApplicationMenuDocumentState): MenuItemConstructorOptions {
    const sourceWindowId = activeWindow?.id ?? null;
    const hasTargets = sourceWindowId === null ? false : getOtherWindows(sourceWindowId).length > 0;
    const canMoveActiveTabToNewWindow = state.canTransferActiveTab && getWindowTabCount(activeWindow) > 1;

    return {
        label: te('menu.window'),
        submenu: [
            { role: 'minimize' },
            // Close Tab owns CmdOrCtrl+W. Off macOS the window's accelerator
            // table keeps the last menu item bound to a key, so the role's
            // default Ctrl+W would close the window instead of the tab.
            config.isMac
                ? { role: 'close' }
                : {
                      role: 'close',
                      accelerator: 'Ctrl+Shift+W',
                  },
            { type: 'separator' },
            {
                label: te('menu.moveActiveTabToNewWindow'),
                enabled: sourceWindowId !== null && canMoveActiveTabToNewWindow,
                click: () => {
                    sendWindowTabsAction(sourceWindowId, { kind: 'move-tab-to-new-window' });
                },
            },
            {
                label: te('menu.moveActiveTabToWindow'),
                enabled: sourceWindowId !== null && state.canTransferActiveTab && hasTargets,
                submenu:
                    sourceWindowId === null
                        ? [
                              {
                                  label: te('menu.noOtherWindows'),
                                  enabled: false,
                              },
                          ]
                        : buildMoveToWindowSubmenu(sourceWindowId, undefined),
            },
            {
                label: te('menu.mergeWindowInto'),
                enabled: sourceWindowId !== null && hasTargets,
                submenu:
                    sourceWindowId === null
                        ? [
                              {
                                  label: te('menu.noOtherWindows'),
                                  enabled: false,
                              },
                          ]
                        : buildMergeWindowSubmenu(sourceWindowId),
            },
            ...(config.isMac ? [{ type: 'separator' as const }, { role: 'front' as const }] : []),
        ],
    };
}

function getHelpMenu(): MenuItemConstructorOptions {
    return {
        label: te('menu.help'),
        submenu: [
            createWindowMenuAction({
                label: te('menu.checkForUpdates'),
                channel: CORE_IPC_EVENT_CHANNELS.menuCheckForUpdates,
            }),
            { type: 'separator' },
            config.isMac
                ? { role: 'about' }
                : {
                      label: te('menu.about'),
                      click: () => {
                          app.showAboutPanel();
                      },
                  },
            { type: 'separator' },
            {
                label: te('menu.acknowledgements'),
                click: (_item, window) => {
                    const targetWindow = resolveWindowFromMenuContext(window);
                    if (!targetWindow || targetWindow.isDestroyed() || targetWindow.webContents.isDestroyed()) {
                        return;
                    }

                    void targetWindow.webContents.executeJavaScript(OPEN_ACKNOWLEDGEMENTS_PAGE_SCRIPT, true).catch((error) => {
                        logger.warn('Failed to open acknowledgements page', { error: getErrorMessage(error) });
                    });
                },
            },
        ],
    };
}

function getMacAppMenu(): MenuItemConstructorOptions {
    return {
        label: getAppName(),
        submenu: [
            { role: 'about' },
            { type: 'separator' },
            { role: 'services' },
            { type: 'separator' },
            { role: 'hide' },
            { role: 'hideOthers' },
            { role: 'unhide' },
            { type: 'separator' },
            { role: 'quit' },
        ],
    };
}

function buildMenuTemplate(activeWindow: BrowserWindow | null): MenuItemConstructorOptions[] {
    const template: MenuItemConstructorOptions[] = [];
    const state = getWindowDocumentState(activeWindow);

    if (config.isMac) {
        template.push(getMacAppMenu());
    }

    template.push(
        getFileMenu(state),
        getEditMenu(state),
        ...(state.supportsPdfMutation ? [getPagesMenu(state)] : []),
        getViewMenu(state),
        ...(state.supportsPdfMutation ? [getAnnotateMenu(state)] : []),
        ...(state.supportsTextReview || state.canOpenOcr || state.canOpenScanCleanup ? [getScanMenu(state)] : []),
        getWindowMenu(activeWindow, state),
        getHelpMenu(),
    );

    return template;
}

function rebuildMenuNow() {
    const activeWindow = getFocusedAppWindow();
    const template = buildMenuTemplate(activeWindow);
    const menu = Menu.buildFromTemplate(template);
    Menu.setApplicationMenu(menu);
}

function flushPendingMenuRebuild() {
    if (menuRebuildTimer) {
        clearTimeout(menuRebuildTimer);
        menuRebuildTimer = null;
        rebuildMenuNow();
    }
}

function rebuildMenu(immediate = false) {
    if (immediate) {
        if (menuRebuildTimer) {
            clearTimeout(menuRebuildTimer);
            menuRebuildTimer = null;
        }
        rebuildMenuNow();
        return;
    }

    if (menuRebuildTimer) {
        return;
    }

    menuRebuildTimer = setTimeout(() => {
        menuRebuildTimer = null;
        rebuildMenuNow();
    }, MENU_REBUILD_DEBOUNCE_MS);
}

function rebuildMenuForWindowStateChange(windowId: number, immediate = false) {
    if (!menuInitialized) {
        return;
    }
    const focusedWindow = getFocusedAppWindow();
    if (focusedWindow?.id === windowId) {
        rebuildMenu(immediate);
    }
}

function trackWindowForMenu(window: BrowserWindow) {
    const windowId = window.id;
    if (trackedWindowIds.has(windowId)) {
        return;
    }

    trackedWindowIds.add(windowId);

    window.on('page-title-updated', () => {
        rebuildMenu();
    });

    onWindowClosed(window, () => {
        trackedWindowIds.delete(windowId);
        menuDocumentStateByWindow.delete(windowId);
        menuTabCountByWindow.delete(windowId);
        rebuildMenu(true);
    });
}

function registerMenuListeners() {
    if (listenersRegistered) {
        return;
    }

    listenersRegistered = true;

    app.on('browser-window-focus', () => {
        rebuildMenu();
    });

    app.on('browser-window-blur', () => {
        rebuildMenu();
    });

    app.on('browser-window-created', (_event, window) => {
        trackWindowForMenu(window);
        rebuildMenu();
    });
}

export function setupMenu() {
    registerMenuListeners();
    for (const window of getAllRegisteredAppWindows()) {
        trackWindowForMenu(window);
    }
    menuInitialized = true;
    rebuildMenu(true);
}

export function updateRecentFilesMenu() {
    rebuildMenu();
}

export function refreshMenu() {
    rebuildMenu(true);
}

function normalizeMenuDocumentState(state: boolean | IApplicationMenuDocumentState): TResolvedApplicationMenuDocumentState {
    const hasDocument = typeof state === 'boolean' ? state : state.hasDocument;
    const value = typeof state === 'boolean' ? null : state;
    const interactive = value?.interactive ?? hasDocument;
    const canRepairSave = value?.canRepairSave ?? hasDocument;
    const canContinuousScroll = value?.canContinuousScroll ?? false;
    return {
        hasDocument,
        interactive,
        canSave: value?.canSave ?? hasDocument,
        supportsSaveAs: value?.supportsSaveAs ?? hasDocument,
        canSaveAs: value?.canSaveAs ?? hasDocument,
        supportsRepairSave: value?.supportsRepairSave ?? hasDocument,
        canRepairSave,
        supportsOptimizePdf: value?.supportsOptimizePdf ?? hasDocument,
        canOptimizePdf: value?.canOptimizePdf ?? canRepairSave,
        supportsPrint: value?.supportsPrint ?? hasDocument,
        canPrint: value?.canPrint ?? hasDocument,
        supportsExportDocx: value?.supportsExportDocx ?? hasDocument,
        canExportDocx: value?.canExportDocx ?? hasDocument,
        isExportingDocx: value?.isExportingDocx ?? false,
        supportsRasterExport: value?.supportsRasterExport ?? hasDocument,
        canExportRaster: value?.canExportRaster ?? hasDocument,
        canUndo: value?.canUndo ?? hasDocument,
        canRedo: value?.canRedo ?? hasDocument,
        canNavigateBack: value?.canNavigateBack ?? false,
        canNavigateForward: value?.canNavigateForward ?? false,
        supportsPdfMutation: value?.supportsPdfMutation ?? hasDocument,
        canMutatePages: value?.canMutatePages ?? hasDocument,
        selectedPageCount: value?.selectedPageCount ?? 0,
        totalPages: value?.totalPages ?? 0,
        canOpenOcr: value?.canOpenOcr ?? false,
        canOpenScanCleanup: value?.canOpenScanCleanup ?? false,
        supportsTextReview: value?.supportsTextReview ?? false,
        showTextReview: value?.showTextReview ?? false,
        supportsContinuousScroll: value?.supportsContinuousScroll ?? canContinuousScroll,
        canContinuousScroll: interactive && canContinuousScroll,
        continuousScroll: value?.continuousScroll ?? false,
        supportsViewMode: value?.supportsViewMode ?? hasDocument,
        viewMode: value?.viewMode ?? 'single',
        supportsViewRotation: value?.supportsViewRotation ?? hasDocument,
        viewRotation: value?.viewRotation ?? 0,
        isActualSizeActive: value?.isActualSizeActive ?? false,
        isFitWidthActive: value?.isFitWidthActive ?? false,
        isFitHeightActive: value?.isFitHeightActive ?? false,
        canToggleAssistant: value?.canToggleAssistant ?? hasDocument,
        canCreatePane: value?.canCreatePane ?? true,
        canMaximizePane: value?.canMaximizePane ?? false,
        isPaneMaximized: value?.isPaneMaximized ?? false,
        penTabletMode: value?.penTabletMode ?? false,
        canCloseTab: value?.canCloseTab ?? true,
        canTransferActiveTab: value?.canTransferActiveTab ?? true,
    };
}

function isSameMenuDocumentState(left: TResolvedApplicationMenuDocumentState, right: TResolvedApplicationMenuDocumentState) {
    for (const key of Object.keys(left) as Array<keyof TResolvedApplicationMenuDocumentState>) {
        if (left[key] !== right[key]) {
            return false;
        }
    }
    return true;
}

const ACCELERATOR_RELEVANT_MENU_STATE_KEYS: ReadonlyArray<keyof TResolvedApplicationMenuDocumentState> = [
    'hasDocument',
    'interactive',
    'canSave',
    'supportsSaveAs',
    'canSaveAs',
    'supportsPrint',
    'canPrint',
    'supportsExportDocx',
    'canExportDocx',
    'canUndo',
    'canRedo',
    'canNavigateBack',
    'canNavigateForward',
    'supportsPdfMutation',
    'canMutatePages',
    'canToggleAssistant',
    'canCreatePane',
    'canMaximizePane',
    'canCloseTab',
];

function hasAcceleratorRelevantMenuStateChange(
    previous: TResolvedApplicationMenuDocumentState,
    next: TResolvedApplicationMenuDocumentState,
) {
    return ACCELERATOR_RELEVANT_MENU_STATE_KEYS.some((key) => previous[key] !== next[key]);
}

export function setMenuDocumentState(windowId: number, state: boolean | IApplicationMenuDocumentState) {
    const normalized = normalizeMenuDocumentState(state);
    const previous = menuDocumentStateByWindow.get(windowId) ?? EMPTY_MENU_DOCUMENT_STATE;
    if (isSameMenuDocumentState(previous, normalized)) {
        if (!menuDocumentStateByWindow.has(windowId)) {
            menuDocumentStateByWindow.set(windowId, normalized);
        }
        return;
    }

    menuDocumentStateByWindow.set(windowId, normalized);
    // Keep native accelerator enablement (Cmd+S, Cmd+P, Cmd+W, etc.) synchronous
    // while coalescing purely structural/cosmetic menu state updates.
    rebuildMenuForWindowStateChange(windowId, hasAcceleratorRelevantMenuStateChange(previous, normalized));
}

export type TApplicationMenuItemQuery = { id: string } | { accelerator: string };

export type TApplicationMenuItemActivation =
    | {
          activated: true;
          label: string;
          windowId: number | null;
      }
    | {
          activated: false;
          reason: 'not-found' | 'hidden' | 'disabled' | 'unsupported-role' | 'no-window';
          label?: string;
      };

const MAX_MENU_ITEM_QUERY_LENGTH = 128;

export function decodeApplicationMenuItemQuery(value: unknown): TApplicationMenuItemQuery {
    const isQueryString = (entry: unknown): entry is string =>
        typeof entry === 'string' && entry.trim().length > 0 && entry.length <= MAX_MENU_ITEM_QUERY_LENGTH;
    if (typeof value === 'object' && value !== null) {
        const { id, accelerator } = value as Record<string, unknown>;
        if (isQueryString(id) && accelerator === undefined) {
            return { id };
        }
        if (isQueryString(accelerator) && id === undefined) {
            return { accelerator };
        }
    }
    throw new Error('A menu item query names exactly one of id or accelerator');
}

const ACCELERATOR_MODIFIERS: Record<string, string> = {
    alt: 'Alt',
    altgr: 'AltGr',
    cmd: 'Command',
    command: 'Command',
    control: 'Control',
    ctrl: 'Control',
    meta: 'Super',
    option: 'Alt',
    shift: 'Shift',
    super: 'Super',
};

/** One spelling per accelerator, so `CmdOrCtrl+Shift+Z` finds `Cmd+Shift+Z` on macOS. */
export function normalizeMenuAccelerator(accelerator: string) {
    const parts = accelerator.split('+').map((part) => part.trim());
    const key = (parts.pop() ?? '').toUpperCase();
    const modifiers = parts.map((part) => {
        const name = part.toLowerCase();
        if (name === 'cmdorctrl' || name === 'commandorcontrol') {
            return config.isMac ? 'Command' : 'Control';
        }
        return ACCELERATOR_MODIFIERS[name] ?? part;
    });
    return [...new Set(modifiers)].sort().concat(key).join('+');
}

function findMenuItemsByAccelerator(menu: Electron.Menu, accelerator: string): Electron.MenuItem[] {
    return menu.items.flatMap((item) => [
        ...(item.accelerator && normalizeMenuAccelerator(item.accelerator) === accelerator ? [item] : []),
        ...(item.submenu ? findMenuItemsByAccelerator(item.submenu, accelerator) : []),
    ]);
}

/** Menu order, as a key press walks it: the first available item bound to the key takes it. */
function findMenuItemByAccelerator(menu: Electron.Menu, accelerator: string) {
    const items = findMenuItemsByAccelerator(menu, accelerator);
    return items.find((item) => item.visible && item.enabled) ?? items[0] ?? null;
}

// macOS runs these roles through an AppKit selector instead of MenuItem.click,
// whose role branch skips them there. Quit's selector reaches NSApp without a
// key window. A hidden window is never key, so the rest run what the role runs
// on Linux and Windows, which is also where AppKit's selector ends up.
const MAC_NATIVE_ROLE_ACTIONS: Partial<Record<string, (window: BrowserWindow | null) => void>> = {
    quit: () => Menu.sendActionToFirstResponder('terminate:'),
    close: (window) => window?.close(),
    minimize: (window) => window?.minimize(),
    cut: (window) => window?.webContents.cut(),
    copy: (window) => window?.webContents.copy(),
    paste: (window) => window?.webContents.paste(),
};
// Electron's `nonNativeMacOSRole` roles, which MenuItem.click does run on macOS.
const MAC_SCRIPTED_ROLES = new Set(['forcereload', 'reload', 'resetzoom', 'toggledevtools', 'togglespellchecker', 'zoomin', 'zoomout']);

/**
 * Automation's stand-in for pressing a menu item's accelerator, which a
 * synthesized key event cannot do on macOS: the same item, its enabled and
 * visible state, and the window an accelerator would target. Not the OS key
 * routing itself. The activation is decided now; `runItem` decides when the
 * item runs, so a caller can report it before the item closes its window.
 */
export function activateApplicationMenuItem(
    query: TApplicationMenuItemQuery,
    runItem: (run: () => void) => void = (run) => run(),
): TApplicationMenuItemActivation {
    flushPendingMenuRebuild();
    const menu = Menu.getApplicationMenu();
    const item = !menu
        ? null
        : 'id' in query
          ? menu.getMenuItemById(query.id)
          : findMenuItemByAccelerator(menu, normalizeMenuAccelerator(query.accelerator));
    if (!item) {
        return {
            activated: false,
            reason: 'not-found',
        };
    }
    const { label } = item;
    if (!item.visible || !item.enabled) {
        return {
            activated: false,
            reason: item.visible ? 'disabled' : 'hidden',
            label,
        };
    }

    const window = getFocusedAppWindow();
    const nativeRoleAction = config.isMac && item.role ? MAC_NATIVE_ROLE_ACTIONS[item.role] : undefined;
    if (config.isMac && item.role && !nativeRoleAction && !MAC_SCRIPTED_ROLES.has(item.role)) {
        return {
            activated: false,
            reason: 'unsupported-role',
            label,
        };
    }
    if (nativeRoleAction && item.role !== 'quit' && !window) {
        return {
            activated: false,
            reason: 'no-window',
            label,
        };
    }
    logger.info('Automation activates menu item', { label });
    runItem(() => {
        // The window the key reached closed before the item ran; the item's
        // own fallback would pick another window, which no key press reaches.
        if (window?.isDestroyed()) {
            logger.warn('Automation skipped menu item because its window closed', { label });
            return;
        }
        try {
            if (nativeRoleAction) {
                nativeRoleAction(window);
                return;
            }
            // Electron types MenuItem.click as Function; this is its documented call.
            const click = item.click as (
                event: Electron.KeyboardEvent,
                focusedWindow: BaseWindow | undefined,
                focusedWebContents: Electron.WebContents | undefined,
            ) => void;
            click({ triggeredByAccelerator: true }, window ?? undefined, window?.webContents);
        } catch (error) {
            // The caller already heard the item ran and waits for its effect,
            // which never comes; the session stays up to show why.
            logger.error(
                'Automation menu item failed',
                {
                    code: 'MAIN_AUTOMATION_MENU_ITEM_FAILED',
                    cause: error,
                },
                { label },
            );
        }
    });
    return {
        activated: true,
        label,
        windowId: window?.id ?? null,
    };
}

export function setMenuTabCount(windowId: number, tabCount: number) {
    const normalized = Number.isFinite(tabCount) ? Math.max(0, Math.floor(tabCount)) : 0;
    const previous = menuTabCountByWindow.get(windowId) ?? 0;
    if (previous === normalized) {
        return;
    }

    menuTabCountByWindow.set(windowId, normalized);
    // Only the `> 1` threshold affects the menu (moveActiveTabToNewWindow).
    if (previous > 1 === normalized > 1) {
        return;
    }
    rebuildMenuForWindowStateChange(windowId);
}
