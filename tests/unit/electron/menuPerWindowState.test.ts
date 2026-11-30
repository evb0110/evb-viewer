import {afterEach, beforeEach, describe, expect, it, vi} from 'vitest';

interface IMenuItemLike {
    id?: string;
    label?: string;
    accelerator?: string;
    enabled?: boolean;
    visible?: boolean;
    role?: string;
    type?: string;
    checked?: boolean;
    click?: (item: unknown, window?: unknown) => unknown;
    submenu?: IMenuItemLike[] | unknown;
}

interface IMenuPerWindowStateTestWindow {
    id: number;
    webContents: {
        send: ReturnType<typeof vi.fn>;
        copy: ReturnType<typeof vi.fn>;
        cut: ReturnType<typeof vi.fn>;
        paste: ReturnType<typeof vi.fn>;
        sendInputEvent: ReturnType<typeof vi.fn>;
        undo: ReturnType<typeof vi.fn>;
        redo: ReturnType<typeof vi.fn>;
        executeJavaScript: ReturnType<typeof vi.fn>;
        isDestroyed: ReturnType<typeof vi.fn>;
    };
    close: () => void;
    isDestroyed: () => boolean;
    getTitle: () => string;
    on: (event: string, handler: (...args: unknown[]) => void) => IMenuPerWindowStateTestWindow;
}

const mocks = vi.hoisted(() => ({
    windows: [] as IMenuPerWindowStateTestWindow[],
    buildFromTemplate: vi.fn((template: unknown) => ({
        popup: vi.fn(),
        template,
    })),
    setApplicationMenu: vi.fn(),
    sendActionToFirstResponder: vi.fn(),
    config: {isMac: false},
    appListeners: new Map<string, (...args: unknown[]) => void>(),
    createWindow: (_id: number, _title: string): IMenuPerWindowStateTestWindow => {
        throw new Error('createWindow mock not initialized');
    },
    focusWindow: (_window: IMenuPerWindowStateTestWindow | null): void => {
        throw new Error('focusWindow mock not initialized');
    },
}));

vi.mock('electron', () => {
    class MockBrowserWindow {
        static focusedWindow: MockBrowserWindow | null = null;

        readonly id: number;

        private title: string;

        private destroyed = false;

        private handlers = new Map<string, Array<(...args: unknown[]) => void>>();

        readonly webContents = {
            send: vi.fn(),
            copy: vi.fn(),
            cut: vi.fn(),
            paste: vi.fn(),
            sendInputEvent: vi.fn(),
            undo: vi.fn(),
            redo: vi.fn(),
            executeJavaScript: vi.fn(async () => false),
            isDestroyed: vi.fn(() => false),
        };

        constructor(id: number, title: string) {
            this.id = id;
            this.title = title;
        }

        static getFocusedWindow() {
            return MockBrowserWindow.focusedWindow;
        }

        isDestroyed() {
            return this.destroyed;
        }

        getTitle() {
            return this.title;
        }

        on(event: string, handler: (...args: unknown[]) => void) {
            const existing = this.handlers.get(event) ?? [];
            existing.push(handler);
            this.handlers.set(event, existing);
            return this;
        }

        once(event: string, handler: (...args: unknown[]) => void) {
            const wrapper = Object.assign(
                (...args: unknown[]) => {
                    this.removeListener(event, wrapper);
                    handler(...args);
                },
                {listener: handler},
            );
            return this.on(event, wrapper);
        }

        removeListener(event: string, handler: (...args: unknown[]) => void) {
            const existing = this.handlers.get(event);
            if (!existing) {
                return this;
            }
            this.handlers.set(
                event,
                existing.filter(
                    (candidate) => candidate !== handler && (candidate as {listener?: (...args: unknown[]) => void}).listener !== handler,
                ),
            );
            return this;
        }

        close() {
            this.destroyed = true;
            const listeners = [...(this.handlers.get('closed') ?? [])];
            for (const listener of listeners) {
                listener();
            }
        }
    }

    mocks.createWindow = (id: number, title: string) => new MockBrowserWindow(id, title);
    mocks.focusWindow = (window: IMenuPerWindowStateTestWindow | null) => {
        MockBrowserWindow.focusedWindow = window as MockBrowserWindow | null;
    };

    return {
        app: {
            on: vi.fn((event: string, handler: (...args: unknown[]) => void) => {
                mocks.appListeners.set(event, handler);
            }),
            quit: vi.fn(),
            showAboutPanel: vi.fn(),
        },
        BrowserWindow: MockBrowserWindow,
        Menu: {
            buildFromTemplate: mocks.buildFromTemplate,
            setApplicationMenu: mocks.setApplicationMenu,
            getApplicationMenu: () => toApplicationMenu(getLastMenuTemplate()),
            sendActionToFirstResponder: mocks.sendActionToFirstResponder,
        },
    };
});

vi.mock('@electron/window/registry', () => ({
    getAllRegisteredAppWindows: () => mocks.windows,
    getWindowByIdFromRegistry: (windowId: number) => mocks.windows.find((window) => window.id === windowId) ?? null,
}));

vi.mock('@electron/recentFiles', () => ({getRecentFilesSync: () => []}));

vi.mock('@electron/te', () => ({te: (key: string) => key}));

vi.mock('@electron/config', () => ({config: mocks.config}));

const {activateApplicationMenuItem, decodeApplicationMenuItemQuery, setupMenu, setMenuDocumentState, setMenuTabCount, refreshMenu} =
    await import('@electron/menu');

interface IApplicationMenuItemLike {
    id: string | undefined;
    label: string;
    accelerator: string | undefined;
    role: string | undefined;
    enabled: boolean;
    visible: boolean;
    submenu: IApplicationMenuLike | null;
    click: (event: unknown, window?: unknown) => void;
}

interface IApplicationMenuLike {
    items: IApplicationMenuItemLike[];
    getMenuItemById: (id: string) => IApplicationMenuItemLike | null;
}

// Electron's role defaults that matter for key resolution.
const ROLE_DEFAULT_ACCELERATORS: Record<string, string> = {
    close: 'CommandOrControl+W',
    quit: 'CommandOrControl+Q',
};

/** The installed menu as Electron builds it from a template. */
function toApplicationMenu(template: IMenuItemLike[]): IApplicationMenuLike {
    const items = template.map((entry) => {
        const role = entry.role?.toLowerCase();
        const item: IApplicationMenuItemLike = {
            id: entry.id,
            label: entry.label ?? '',
            role,
            accelerator: entry.accelerator ?? (role ? ROLE_DEFAULT_ACCELERATORS[role] : undefined),
            enabled: entry.enabled ?? true,
            visible: entry.visible ?? true,
            submenu: Array.isArray(entry.submenu) ? toApplicationMenu(entry.submenu as IMenuItemLike[]) : null,
            click: (_event, window) => {
                entry.click?.(item, window);
            },
        };
        return item;
    });
    return {
        items,
        getMenuItemById: (id) =>
            items.find((item) => item.id === id) ??
            items.reduce<IApplicationMenuItemLike | null>((found, item) => found ?? item.submenu?.getMenuItemById(id) ?? null, null),
    };
}

function getLastMenuTemplate(flushPending = true) {
    if (flushPending && vi.isFakeTimers()) {
        vi.advanceTimersByTime(50);
    }
    const lastCall = mocks.buildFromTemplate.mock.calls.at(-1);
    return (lastCall?.[0] as IMenuItemLike[] | undefined) ?? [];
}

async function waitForMenuClickTasks() {
    await Promise.resolve();
    await Promise.resolve();
}

function isSaveEnabled(template: IMenuItemLike[]) {
    const fileMenu = template.find((item) => item.label === 'menu.file');
    const submenu = Array.isArray(fileMenu?.submenu) ? fileMenu.submenu : [];
    const saveItem = submenu.find((item) => item.label === 'menu.save');
    return Boolean(saveItem?.enabled);
}

function isSaveAsEnabled(template: IMenuItemLike[]) {
    const fileMenu = template.find((item) => item.label === 'menu.file');
    const submenu = Array.isArray(fileMenu?.submenu) ? fileMenu.submenu : [];
    const saveAsItem = submenu.find((item) => item.label === 'menu.saveAs');
    return Boolean(saveAsItem?.enabled);
}

function isRepairSaveEnabled(template: IMenuItemLike[]) {
    const fileMenu = template.find((item) => item.label === 'menu.file');
    const submenu = Array.isArray(fileMenu?.submenu) ? fileMenu.submenu : [];
    const repairSaveItem = submenu.find((item) => item.label === 'menu.repairAndSave');
    return Boolean(repairSaveItem?.enabled);
}

function isOptimizePdfEnabled(template: IMenuItemLike[]) {
    const fileMenu = template.find((item) => item.label === 'menu.file');
    const submenu = Array.isArray(fileMenu?.submenu) ? fileMenu.submenu : [];
    const optimizeItem = submenu.find((item) => item.label === 'menu.optimizePdfForInteraction');
    return Boolean(optimizeItem?.enabled);
}

function getFileMenuSubmenu(template: IMenuItemLike[]) {
    const fileMenu = template.find((item) => item.label === 'menu.file');
    return Array.isArray(fileMenu?.submenu) ? fileMenu.submenu : [];
}

function getExportMenuSubmenu(template: IMenuItemLike[]) {
    const exportMenu = getFileMenuSubmenu(template).find((item) => item.label === 'menu.export');
    return Array.isArray(exportMenu?.submenu) ? exportMenu.submenu : [];
}

function isMoveToNewWindowEnabled(template: IMenuItemLike[]) {
    const windowMenu = template.find((item) => item.label === 'menu.window');
    const submenu = Array.isArray(windowMenu?.submenu) ? windowMenu.submenu : [];
    const moveItem = submenu.find((item) => item.label === 'menu.moveActiveTabToNewWindow');
    return Boolean(moveItem?.enabled);
}

function getEditMenuSubmenu(template: IMenuItemLike[]) {
    const editMenu = template.find((item) => item.label === 'menu.edit');
    return Array.isArray(editMenu?.submenu) ? editMenu.submenu : [];
}

function getViewMenuSubmenu(template: IMenuItemLike[]) {
    const viewMenu = template.find((item) => item.label === 'menu.view');
    return Array.isArray(viewMenu?.submenu) ? viewMenu.submenu : [];
}

function getPagesMenuSubmenu(template: IMenuItemLike[]) {
    const pagesMenu = template.find((item) => item.label === 'menu.pages');
    return Array.isArray(pagesMenu?.submenu) ? pagesMenu.submenu : [];
}

describe('menu per-window document state', () => {
    beforeEach(() => {
        vi.useFakeTimers();
        vi.clearAllMocks();
        mocks.windows.length = 0;
        mocks.focusWindow(null);
    });

    afterEach(() => {
        vi.clearAllTimers();
        vi.useRealTimers();
    });

    it('uses focused and surviving window document state independently', () => {
        const firstWindow = mocks.createWindow(1, 'First Window');
        const secondWindow = mocks.createWindow(2, 'Second Window');

        mocks.windows.push(firstWindow, secondWindow);

        mocks.focusWindow(firstWindow);
        setupMenu();

        setMenuDocumentState(1, true);
        setMenuDocumentState(2, false);

        let template = getLastMenuTemplate();
        expect(isSaveEnabled(template)).toBe(true);

        mocks.focusWindow(secondWindow);
        refreshMenu();

        template = getLastMenuTemplate();
        expect(isSaveEnabled(template)).toBe(false);

        setMenuDocumentState(2, true);
        template = getLastMenuTemplate();
        expect(isSaveEnabled(template)).toBe(true);

        mocks.focusWindow(firstWindow);
        refreshMenu();

        template = getLastMenuTemplate();
        expect(isSaveEnabled(template)).toBe(true);

        setMenuDocumentState(1, false);
        expect(isSaveEnabled(getLastMenuTemplate())).toBe(false);
        mocks.windows.splice(0, 1);
        mocks.focusWindow(null);
        firstWindow.close();
        expect(isSaveEnabled(getLastMenuTemplate())).toBe(true);
        expect(isSaveAsEnabled(getLastMenuTemplate())).toBe(true);
        expect(activateApplicationMenuItem({accelerator: 'CmdOrCtrl+S'})).toMatchObject({
            activated: true,
            windowId: secondWindow.id,
        });
    });

    it('disables save while keeping document actions enabled when a document is clean', () => {
        const firstWindow = mocks.createWindow(1, 'First Window');
        mocks.windows.push(firstWindow);
        mocks.focusWindow(firstWindow);

        setupMenu();
        setMenuDocumentState(1, {
            hasDocument: true,
            canSave: false,
        });

        const template = getLastMenuTemplate();
        const fileSubmenu = getFileMenuSubmenu(template);

        expect(isSaveEnabled(template)).toBe(false);
        expect(isSaveAsEnabled(template)).toBe(true);
        expect(isRepairSaveEnabled(template)).toBe(true);
        expect(isOptimizePdfEnabled(template)).toBe(true);
        expect(fileSubmenu.find((item) => item.label === 'menu.print')?.enabled).toBe(true);
    });

    it('tracks save-as availability separately from document and save state', () => {
        const firstWindow = mocks.createWindow(1, 'First Window');
        mocks.windows.push(firstWindow);
        mocks.focusWindow(firstWindow);

        setupMenu();
        setMenuDocumentState(1, {
            hasDocument: true,
            canSave: true,
            canSaveAs: false,
        });

        let template = getLastMenuTemplate();
        expect(isSaveEnabled(template)).toBe(true);
        expect(isSaveAsEnabled(template)).toBe(false);

        setMenuDocumentState(1, {
            hasDocument: true,
            canSave: false,
            canSaveAs: true,
        });

        template = getLastMenuTemplate();
        expect(isSaveEnabled(template)).toBe(false);
        expect(isSaveAsEnabled(template)).toBe(true);
    });

    it('tracks optimize availability separately from repair availability', () => {
        const firstWindow = mocks.createWindow(1, 'First Window');
        mocks.windows.push(firstWindow);
        mocks.focusWindow(firstWindow);

        setupMenu();
        setMenuDocumentState(1, {
            hasDocument: true,
            canSave: false,
            canRepairSave: true,
            canOptimizePdf: false,
        });

        let template = getLastMenuTemplate();
        expect(isRepairSaveEnabled(template)).toBe(true);
        expect(isOptimizePdfEnabled(template)).toBe(false);

        setMenuDocumentState(1, {
            hasDocument: true,
            canSave: false,
            canRepairSave: true,
            canOptimizePdf: true,
        });

        template = getLastMenuTemplate();
        expect(isOptimizePdfEnabled(template)).toBe(true);
    });

    it('disables move-to-new-window when focused window has one tab', () => {
        const firstWindow = mocks.createWindow(1, 'First Window');
        const secondWindow = mocks.createWindow(2, 'Second Window');

        mocks.windows.push(firstWindow, secondWindow);

        mocks.focusWindow(firstWindow);
        setupMenu();

        setMenuTabCount(1, 1);

        let template = getLastMenuTemplate();
        expect(isMoveToNewWindowEnabled(template)).toBe(false);

        setMenuTabCount(1, 2);
        template = getLastMenuTemplate();
        expect(isMoveToNewWindowEnabled(template)).toBe(true);
    });

    it('keeps native edit roles available for focused text inputs', () => {
        const window = mocks.createWindow(1, 'Window');

        mocks.windows.push(window);
        mocks.focusWindow(window);
        setupMenu();

        const roles = getEditMenuSubmenu(getLastMenuTemplate())
            .map((item) => item.role)
            .filter(Boolean);

        expect(roles).toEqual(expect.arrayContaining(['cut', 'copy', 'paste']));
    });

    it('installs the built native application menu instead of clearing it', () => {
        const window = mocks.createWindow(1, 'Window');

        mocks.windows.push(window);
        mocks.focusWindow(window);
        setupMenu();

        const builtMenu = mocks.buildFromTemplate.mock.results.at(-1)?.value;
        expect(builtMenu).toBeDefined();
        expect(mocks.setApplicationMenu).toHaveBeenLastCalledWith(builtMenu);
        expect(mocks.setApplicationMenu).not.toHaveBeenCalledWith(null);
    });

    it('adds print current page to the native file menu', () => {
        const window = mocks.createWindow(1, 'Window');

        mocks.windows.push(window);
        mocks.focusWindow(window);
        setupMenu();
        setMenuDocumentState(1, true);

        const printCurrentPageItem = getFileMenuSubmenu(getLastMenuTemplate()).find((item) => item.label === 'menu.printCurrentPage');

        expect(printCurrentPageItem?.enabled).toBe(true);
        printCurrentPageItem?.click?.({}, window);
        expect(window.webContents.send).toHaveBeenCalledWith('menu:printCurrentPage');
    });

    it('shows a capability-aware checked continuous-scroll command', () => {
        const window = mocks.createWindow(1, 'Window');
        mocks.windows.push(window);
        mocks.focusWindow(window);
        setupMenu();

        setMenuDocumentState(1, {
            hasDocument: true,
            canSave: false,
            interactive: true,
            canContinuousScroll: true,
            continuousScroll: true,
        });

        const item = getViewMenuSubmenu(getLastMenuTemplate()).find((candidate) => candidate.label === 'zoom.continuousScroll');
        expect(item).toMatchObject({
            enabled: true,
            type: 'checkbox',
            checked: true,
        });
        item?.click?.({}, window);
        expect(window.webContents.send).toHaveBeenCalledWith('menu:toggleContinuousScroll');
    });

    it('shows whole-document view rotation commands separately from page mutation', () => {
        const window = mocks.createWindow(1, 'Window');
        mocks.windows.push(window);
        mocks.focusWindow(window);
        setupMenu();

        setMenuDocumentState(1, {
            hasDocument: true,
            canSave: false,
            interactive: true,
            supportsPdfMutation: false,
            canMutatePages: false,
            supportsViewRotation: true,
            viewRotation: 90,
        });

        const viewItems = getViewMenuSubmenu(getLastMenuTemplate());
        expect(viewItems.find((item) => item.label === 'menu.rotateViewClockwise')).toMatchObject({enabled: true});
        expect(viewItems.find((item) => item.label === 'menu.rotateViewCounterclockwise')).toMatchObject({enabled: true});
        expect(getPagesMenuSubmenu(getLastMenuTemplate())).toHaveLength(0);

        expect(activateApplicationMenuItem({id: 'rotate-view-clockwise'})).toMatchObject({activated: true});
        expect(activateApplicationMenuItem({id: 'rotate-view-counterclockwise'})).toMatchObject({activated: true});
        expect(window.webContents.send).toHaveBeenCalledWith('menu:viewRotationCw');
        expect(window.webContents.send).toHaveBeenCalledWith('menu:viewRotationCcw');
    });

    it('disables View commands while the active document is still opening', () => {
        const window = mocks.createWindow(1, 'Window');
        mocks.windows.push(window);
        mocks.focusWindow(window);
        setupMenu();

        setMenuDocumentState(1, {
            hasDocument: true,
            canSave: false,
            interactive: false,
            canContinuousScroll: true,
            continuousScroll: true,
        });

        const viewItems = getViewMenuSubmenu(getLastMenuTemplate());
        expect(viewItems.find((item) => item.label === 'menu.zoomIn')?.enabled).toBe(false);
        expect(viewItems.find((item) => item.label === 'zoom.continuousScroll')?.enabled).toBe(false);
        expect(viewItems.find((item) => item.id === 'navigate-back')?.enabled).toBe(false);
        expect(viewItems.find((item) => item.id === 'navigate-forward')?.enabled).toBe(false);
    });

    it('syncs Back and Forward View menu items with active view history state and platform accelerators', () => {
        const window = mocks.createWindow(1, 'Window');
        mocks.windows.push(window);
        mocks.focusWindow(window);
        setupMenu();

        setMenuDocumentState(1, {
            hasDocument: true,
            canSave: false,
            interactive: true,
            canNavigateBack: false,
            canNavigateForward: false,
        });
        let viewItems = getViewMenuSubmenu(getLastMenuTemplate());
        expect(viewItems.find((item) => item.id === 'navigate-back')).toMatchObject({
            label: 'menu.navigateBack',
            accelerator: 'Alt+Left',
            enabled: false,
        });
        expect(viewItems.find((item) => item.id === 'navigate-forward')).toMatchObject({
            label: 'menu.navigateForward',
            accelerator: 'Alt+Right',
            enabled: false,
        });

        setMenuDocumentState(1, {
            hasDocument: true,
            canSave: false,
            interactive: true,
            canNavigateBack: true,
            canNavigateForward: true,
        });
        expect(activateApplicationMenuItem({id: 'navigate-back'})).toMatchObject({activated: true});
        expect(activateApplicationMenuItem({id: 'navigate-forward'})).toMatchObject({activated: true});
        expect(window.webContents.send).toHaveBeenCalledWith('menu:navigateBack');
        expect(window.webContents.send).toHaveBeenCalledWith('menu:navigateForward');

        mocks.config.isMac = true;
        refreshMenu();
        viewItems = getViewMenuSubmenu(getLastMenuTemplate());
        expect(viewItems.find((item) => item.id === 'navigate-back')?.accelerator).toBe('Cmd+[');
        expect(viewItems.find((item) => item.id === 'navigate-forward')?.accelerator).toBe('Cmd+]');
        mocks.config.isMac = false;
    });

    it('routes undo to the focused text input instead of the document action', async () => {
        const window = mocks.createWindow(1, 'Window');
        window.webContents.executeJavaScript.mockResolvedValueOnce(true);

        mocks.windows.push(window);
        mocks.focusWindow(window);
        setupMenu();
        setMenuDocumentState(1, true);

        const undoItem = getEditMenuSubmenu(getLastMenuTemplate()).find((item) => item.label === 'menu.undo');
        undoItem?.click?.({}, window);
        await waitForMenuClickTasks();

        expect(window.webContents.undo).toHaveBeenCalledOnce();
        expect(window.webContents.send).not.toHaveBeenCalledWith('menu:undo');
    });

    it('queues Select All on the menu window keyboard input stream', () => {
        const focusedWindow = mocks.createWindow(1, 'Focused window');
        const menuWindow = mocks.createWindow(2, 'Menu window');
        mocks.windows.push(focusedWindow, menuWindow);
        mocks.focusWindow(focusedWindow);
        setupMenu();
        const item = getEditMenuSubmenu(getLastMenuTemplate()).find((candidate) => candidate.label === 'menu.selectAll');
        expect(item).toBeDefined();
        item?.click?.({}, menuWindow);
        expect(menuWindow.webContents.sendInputEvent).toHaveBeenCalledWith({
            type: 'keyDown',
            keyCode: 'A',
            modifiers: ['control'],
        });
        expect(focusedWindow.webContents.sendInputEvent).not.toHaveBeenCalled();
    });

    it('does not queue Select All on destroyed web contents', () => {
        const window = mocks.createWindow(1, 'Window');
        mocks.windows.push(window);
        mocks.focusWindow(window);
        setupMenu();
        window.webContents.isDestroyed.mockReturnValue(true);
        const item = getEditMenuSubmenu(getLastMenuTemplate()).find((candidate) => candidate.label === 'menu.selectAll');
        item?.click?.({}, window);
        expect(window.webContents.sendInputEvent).not.toHaveBeenCalled();
    });

    it('does not invoke native undo when the window closes during the text focus probe', async () => {
        const window = mocks.createWindow(1, 'Window');
        window.webContents.executeJavaScript.mockImplementationOnce(async () => {
            window.close();
            return true;
        });

        mocks.windows.push(window);
        mocks.focusWindow(window);
        setupMenu();
        setMenuDocumentState(1, true);

        const undoItem = getEditMenuSubmenu(getLastMenuTemplate()).find((item) => item.label === 'menu.undo');
        undoItem?.click?.({}, window);
        await waitForMenuClickTasks();

        expect(window.webContents.undo).not.toHaveBeenCalled();
        expect(window.webContents.send).not.toHaveBeenCalledWith('menu:undo');
    });

    it('routes undo to the document action when text input is not focused', async () => {
        const window = mocks.createWindow(1, 'Window');
        window.webContents.executeJavaScript.mockResolvedValueOnce(false);

        mocks.windows.push(window);
        mocks.focusWindow(window);
        setupMenu();
        setMenuDocumentState(1, true);

        const undoItem = getEditMenuSubmenu(getLastMenuTemplate()).find((item) => item.label === 'menu.undo');
        undoItem?.click?.({}, window);
        await waitForMenuClickTasks();

        expect(window.webContents.undo).not.toHaveBeenCalled();
        expect(window.webContents.send).toHaveBeenCalledWith('menu:undo');
    });

    it('replaces the multi-level pane matrix with two direct pane-creation commands', () => {
        const window = mocks.createWindow(1, 'Window');
        mocks.windows.push(window);
        mocks.focusWindow(window);
        setupMenu();

        setMenuDocumentState(1, {
            hasDocument: false,
            canSave: false,
            canCreatePane: true,
        });

        const viewItems = getViewMenuSubmenu(getLastMenuTemplate());
        expect(viewItems.find((item) => item.label === 'menu.editorPanes')).toBeUndefined();
        expect(viewItems.filter((item) => item.label === 'menu.newPaneRight')).toHaveLength(1);
        expect(viewItems.filter((item) => item.label === 'menu.newPaneDown')).toHaveLength(1);
        expect(viewItems.some((item) => item.label?.includes('focusPane'))).toBe(false);

        setMenuDocumentState(1, {
            hasDocument: false,
            canSave: false,
            canCreatePane: false,
        });

        const disabledViewItems = getViewMenuSubmenu(getLastMenuTemplate());
        expect(disabledViewItems.find((item) => item.label === 'menu.newPaneRight')?.enabled).toBe(false);
        expect(disabledViewItems.find((item) => item.label === 'menu.newPaneDown')?.enabled).toBe(false);
    });

    it('keeps developer tools in the View menu after pane commands', () => {
        const window = mocks.createWindow(1, 'Window');
        mocks.windows.push(window);
        mocks.focusWindow(window);
        setupMenu();

        const viewItems = getViewMenuSubmenu(getLastMenuTemplate());
        const devToolsIndex = viewItems.findIndex((item) => item.role === 'toggleDevTools');

        expect(devToolsIndex).toBeGreaterThan(0);
        expect(viewItems[devToolsIndex - 2]?.label).toBe('menu.newPaneDown');
        expect(viewItems[devToolsIndex - 1]).toMatchObject({type: 'separator'});
    });

    it('shows Pages only for mutable PDFs and requires a valid selection', () => {
        const window = mocks.createWindow(1, 'Window');
        mocks.windows.push(window);
        mocks.focusWindow(window);
        setupMenu();

        setMenuDocumentState(1, {
            hasDocument: true,
            canSave: false,
            supportsPdfMutation: false,
        });
        expect(getLastMenuTemplate().find((item) => item.label === 'menu.pages')).toBeUndefined();

        setMenuDocumentState(1, {
            hasDocument: true,
            canSave: false,
            supportsPdfMutation: true,
            canMutatePages: true,
            selectedPageCount: 0,
            totalPages: 3,
        });
        let pagesItems = getPagesMenuSubmenu(getLastMenuTemplate());
        expect(pagesItems.find((item) => item.label === 'menu.deleteSelectedPages')?.enabled).toBe(false);
        expect(pagesItems.find((item) => item.label === 'menu.rotateClockwise')?.enabled).toBe(false);
        expect(pagesItems.find((item) => item.label === 'menu.insertPages')?.enabled).toBe(true);

        setMenuDocumentState(1, {
            hasDocument: true,
            canSave: false,
            supportsPdfMutation: true,
            canMutatePages: true,
            selectedPageCount: 2,
            totalPages: 3,
        });
        pagesItems = getPagesMenuSubmenu(getLastMenuTemplate());
        expect(pagesItems.find((item) => item.label === 'menu.deleteSelectedPages')?.enabled).toBe(true);
        expect(pagesItems.find((item) => item.label === 'menu.extractSelectedPages')?.enabled).toBe(true);

        setMenuDocumentState(1, {
            hasDocument: true,
            canSave: false,
            supportsPdfMutation: true,
            canMutatePages: true,
            selectedPageCount: 3,
            totalPages: 3,
        });
        pagesItems = getPagesMenuSubmenu(getLastMenuTemplate());
        expect(pagesItems.find((item) => item.label === 'menu.deleteSelectedPages')?.enabled).toBe(false);
    });

    it('reports current fit and page-layout state with native radio items', () => {
        const window = mocks.createWindow(1, 'Window');
        mocks.windows.push(window);
        mocks.focusWindow(window);
        setupMenu();

        setMenuDocumentState(1, {
            hasDocument: true,
            canSave: false,
            interactive: true,
            supportsViewMode: true,
            viewMode: 'facing',
            isFitWidthActive: true,
        });

        const viewItems = getViewMenuSubmenu(getLastMenuTemplate());
        expect(viewItems.find((item) => item.label === 'menu.fitWidth')).toMatchObject({
            type: 'radio',
            checked: true,
        });
        expect(viewItems.find((item) => item.label === 'menu.facingPages')).toMatchObject({
            type: 'radio',
            checked: true,
        });
        expect(viewItems.find((item) => item.label === 'menu.singlePage')?.checked).toBe(false);
    });

    it('omits inapplicable exports and assistant controls', () => {
        const window = mocks.createWindow(1, 'Window');
        mocks.windows.push(window);
        mocks.focusWindow(window);
        setupMenu();

        setMenuDocumentState(1, {
            hasDocument: true,
            canSave: false,
            supportsExportDocx: false,
            supportsRasterExport: true,
            canExportRaster: true,
            canToggleAssistant: false,
        });

        const fileItems = getFileMenuSubmenu(getLastMenuTemplate());
        const exportMenu = fileItems.find((item) => item.label === 'menu.export');
        const exportItems = Array.isArray(exportMenu?.submenu) ? exportMenu.submenu : [];
        expect(exportItems.map((item: IMenuItemLike) => item.label)).toEqual(['menu.exportImages', 'menu.exportMultiPageTiff']);
        expect(getViewMenuSubmenu(getLastMenuTemplate()).find((item) => item.label === 'menu.assistant')).toBeUndefined();
    });

    it('keeps native DOCX export enabled as Cancel while it is running', () => {
        const window = mocks.createWindow(1, 'Window');
        mocks.windows.push(window);
        mocks.focusWindow(window);
        setupMenu();

        setMenuDocumentState(1, {
            hasDocument: true,
            canSave: false,
            supportsExportDocx: true,
            canExportDocx: true,
        });
        expect(getExportMenuSubmenu(getLastMenuTemplate()).find((item: IMenuItemLike) => item.label === 'menu.exportDocx')).toMatchObject({
            enabled: true,
        });

        setMenuDocumentState(1, {
            hasDocument: true,
            canSave: false,
            supportsExportDocx: true,
            canExportDocx: true,
            isExportingDocx: true,
        });
        expect(getExportMenuSubmenu(getLastMenuTemplate()).find((item: IMenuItemLike) => item.label === 'ocr.cancel')).toMatchObject({
            enabled: true,
        });
    });

    it('uses active-tab applicability for close and window transfer commands', () => {
        const window = mocks.createWindow(1, 'Window');
        mocks.windows.push(window);
        mocks.focusWindow(window);
        setupMenu();
        setMenuTabCount(1, 2);

        setMenuDocumentState(1, {
            hasDocument: false,
            canSave: false,
            canCloseTab: false,
            canTransferActiveTab: false,
        });

        expect(getFileMenuSubmenu(getLastMenuTemplate()).find((item) => item.label === 'menu.closeTab')?.enabled).toBe(false);
        expect(isMoveToNewWindowEnabled(getLastMenuTemplate())).toBe(false);
    });

    it('coalesces rapid menu document-state and tab-count updates into one OS menu rebuild', () => {
        const window = mocks.createWindow(99, 'Fresh Window');
        mocks.windows.push(window);
        mocks.focusWindow(window);
        setupMenu();
        mocks.buildFromTemplate.mockClear();
        mocks.setApplicationMenu.mockClear();

        // Startup no-op defaults: matching empty state and tabCount 1 do not rebuild.
        setMenuDocumentState(99, {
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
            supportsPdfMutation: false,
            canMutatePages: false,
            selectedPageCount: 0,
            totalPages: 0,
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
            canCloseTab: false,
            canTransferActiveTab: false,
        });
        setMenuTabCount(99, 1);
        vi.advanceTimersByTime(100);
        expect(mocks.buildFromTemplate).not.toHaveBeenCalled();

        // Tab count (debounced) followed by accelerator-relevant document state (immediate)
        // coalesces into a single synchronous OS menu rebuild so Cmd+S is live immediately.
        setMenuTabCount(99, 2);
        expect(mocks.buildFromTemplate).not.toHaveBeenCalled();

        setMenuDocumentState(99, true);
        expect(mocks.buildFromTemplate).toHaveBeenCalledTimes(1);
        expect(mocks.setApplicationMenu).toHaveBeenCalledTimes(1);
        const template = getLastMenuTemplate(false);
        expect(isSaveEnabled(template)).toBe(true);
        expect(isMoveToNewWindowEnabled(template)).toBe(true);

        // No trailing debounced rebuild fires after the synchronous rebuild absorbed it.
        vi.advanceTimersByTime(100);
        expect(mocks.buildFromTemplate).toHaveBeenCalledTimes(1);

        // Changing tab count from 2 to 3 keeps `> 1` unchanged and does not rebuild.
        setMenuTabCount(99, 3);
        vi.advanceTimersByTime(100);
        expect(mocks.buildFromTemplate).toHaveBeenCalledTimes(1);

        // Non-accelerator cosmetic updates coalesce through the debounce window.
        setMenuDocumentState(99, {hasDocument: true, canSave: true, selectedPageCount: 1, totalPages: 4});
        setMenuDocumentState(99, {hasDocument: true, canSave: true, selectedPageCount: 2, totalPages: 4});
        expect(mocks.buildFromTemplate).toHaveBeenCalledTimes(1);
        vi.advanceTimersByTime(40);
        expect(mocks.buildFromTemplate).toHaveBeenCalledTimes(2);

        // Undo/Redo enablement changes (CmdOrCtrl+Z / Cmd+Shift+Z) rebuild synchronously.
        setMenuDocumentState(99, {hasDocument: true, canSave: true, canUndo: false, selectedPageCount: 2, totalPages: 4});
        expect(mocks.buildFromTemplate).toHaveBeenCalledTimes(3);
        window.close();
    });

    it('flushes a pending debounced menu rebuild synchronously before activating an item', () => {
        const window = mocks.createWindow(100, 'Flush Window');
        mocks.windows.push(window);
        mocks.focusWindow(window);
        setupMenu();
        setMenuDocumentState(100, {hasDocument: true, canSave: true, selectedPageCount: 0, totalPages: 3});
        mocks.buildFromTemplate.mockClear();

        // Non-accelerator selection update schedules a debounced rebuild.
        setMenuDocumentState(100, {hasDocument: true, canSave: true, selectedPageCount: 1, totalPages: 3});
        expect(mocks.buildFromTemplate).not.toHaveBeenCalled();

        expect(activateApplicationMenuItem({id: 'rotate-pages-clockwise'})).toMatchObject({
            activated: true,
            windowId: 100,
        });
        expect(mocks.buildFromTemplate).toHaveBeenCalledTimes(1);
        expect(window.webContents.send).toHaveBeenCalledWith('menu:rotateCw');
        window.close();
    });
});

describe('automation menu item activation', () => {
    beforeEach(() => {
        vi.clearAllMocks();
        mocks.windows.length = 0;
        mocks.focusWindow(null);
        mocks.config.isMac = false;
    });

    it.each([false, true])('runs the item a key resolves to in the first window when none is focused (macOS %s)', (isMac) => {
        mocks.config.isMac = isMac;
        const firstWindow = mocks.createWindow(1, 'First');
        const secondWindow = mocks.createWindow(2, 'Second');
        mocks.windows.push(firstWindow, secondWindow);
        setupMenu();
        setMenuDocumentState(1, true);
        const closeWindow = vi.spyOn(firstWindow, 'close');

        // On macOS Window > Close also has Cmd+W; File > Close Tab comes first.
        expect(activateApplicationMenuItem({accelerator: 'CmdOrCtrl+W'})).toEqual({
            activated: true,
            label: 'menu.closeTab',
            windowId: 1,
        });
        expect(firstWindow.webContents.send).toHaveBeenCalledWith('menu:closeTab');
        expect(secondWindow.webContents.send).not.toHaveBeenCalled();
        expect(closeWindow).not.toHaveBeenCalled();
    });

    it('reports the activation before a deferred item runs, against the window the key reached', () => {
        const firstWindow = mocks.createWindow(1, 'First');
        const secondWindow = mocks.createWindow(2, 'Second');
        mocks.windows.push(firstWindow, secondWindow);
        setupMenu();
        setMenuDocumentState(1, true);
        const deferred: Array<() => void> = [];

        expect(activateApplicationMenuItem({accelerator: 'CmdOrCtrl+W'}, (run) => deferred.push(run))).toEqual({
            activated: true,
            label: 'menu.closeTab',
            windowId: 1,
        });
        expect(firstWindow.webContents.send).not.toHaveBeenCalled();

        mocks.focusWindow(secondWindow);
        deferred.forEach((run) => run());
        expect(firstWindow.webContents.send).toHaveBeenCalledWith('menu:closeTab');
        expect(secondWindow.webContents.send).not.toHaveBeenCalled();
    });

    it('skips a deferred item whose window closed and keeps a failing item from escaping', () => {
        const firstWindow = mocks.createWindow(1, 'First');
        const secondWindow = mocks.createWindow(2, 'Second');
        mocks.windows.push(firstWindow, secondWindow);
        setupMenu();
        setMenuDocumentState(1, true);
        const deferred: Array<() => void> = [];

        activateApplicationMenuItem({accelerator: 'CmdOrCtrl+W'}, (run) => deferred.push(run));
        firstWindow.isDestroyed = () => true;
        mocks.focusWindow(secondWindow);
        deferred.splice(0).forEach((run) => run());
        expect(firstWindow.webContents.send).not.toHaveBeenCalled();
        expect(secondWindow.webContents.send).not.toHaveBeenCalled();

        setMenuDocumentState(2, true);
        activateApplicationMenuItem({accelerator: 'CmdOrCtrl+W'}, (run) => deferred.push(run));
        // sendToWindow checks the renderer before its own try, so this throw
        // reaches the deferred run's guard.
        secondWindow.webContents.isDestroyed.mockImplementation(() => {
            throw new Error('renderer gone');
        });
        expect(() => deferred.splice(0).forEach((run) => run())).not.toThrow();
        expect(secondWindow.webContents.isDestroyed).toHaveBeenCalled();
        expect(secondWindow.webContents.send).not.toHaveBeenCalled();
    });

    it('reports a disabled item and does not run it', () => {
        const window = mocks.createWindow(1, 'Window');
        mocks.windows.push(window);
        setupMenu();
        setMenuDocumentState(1, {
            hasDocument: true,
            canSave: false,
            canCloseTab: false,
        });

        expect(activateApplicationMenuItem({accelerator: 'Ctrl+W'})).toEqual({
            activated: false,
            reason: 'disabled',
            label: 'menu.closeTab',
        });
        expect(activateApplicationMenuItem({accelerator: 'Ctrl+Alt+F12'})).toEqual({
            activated: false,
            reason: 'not-found',
        });
        expect(window.webContents.send).not.toHaveBeenCalled();
    });

    it('passes a key to the next item bound to it when the first is unavailable on macOS', () => {
        mocks.config.isMac = true;
        const window = mocks.createWindow(1, 'Window');
        mocks.windows.push(window);
        setupMenu();
        const closeWindow = vi.spyOn(window, 'close');

        // No tab to close, so Cmd+W reaches Window > Close.
        expect(activateApplicationMenuItem({accelerator: 'Cmd+W'})).toMatchObject({
            activated: true,
            windowId: 1,
        });
        expect(closeWindow).toHaveBeenCalledOnce();
        expect(window.webContents.send).not.toHaveBeenCalled();
    });

    it('reports a window role that has no window to act on', () => {
        mocks.config.isMac = true;
        setupMenu();

        expect(activateApplicationMenuItem({accelerator: 'Cmd+W'})).toMatchObject({
            activated: false,
            reason: 'no-window',
        });
    });

    it('finds an item without an accelerator by id', () => {
        const window = mocks.createWindow(1, 'Window');
        mocks.windows.push(window);
        setupMenu();

        expect(activateApplicationMenuItem({id: 'new-pane-down'})).toMatchObject({activated: true});
        expect(window.webContents.send).toHaveBeenCalledWith('menu:splitEditor', 'down');
    });

    it('sends Quit the AppKit action its native menu item sends on macOS', () => {
        mocks.config.isMac = true;
        mocks.windows.push(mocks.createWindow(1, 'Window'));
        setupMenu();

        expect(activateApplicationMenuItem({accelerator: 'Cmd+Q'})).toMatchObject({activated: true});
        expect(mocks.sendActionToFirstResponder).toHaveBeenCalledWith('terminate:');
    });

    it('accepts a query naming exactly one of id or accelerator', () => {
        expect(decodeApplicationMenuItemQuery({id: 'new-pane-right'})).toEqual({id: 'new-pane-right'});
        expect(() =>
            decodeApplicationMenuItemQuery({
                id: 'new-pane-right',
                accelerator: 'Ctrl+W',
            }),
        ).toThrow();
        expect(() => decodeApplicationMenuItemQuery({id: ''})).toThrow();
        expect(() => decodeApplicationMenuItemQuery('Ctrl+W')).toThrow();
    });
});
