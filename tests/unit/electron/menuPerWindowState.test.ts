import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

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
    config: { isMac: false },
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
                { listener: handler },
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
                    (candidate) => candidate !== handler && (candidate as { listener?: (...args: unknown[]) => void }).listener !== handler,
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

vi.mock('@electron/recentFiles', () => ({ getRecentFilesSync: () => [] }));

vi.mock('@electron/te', () => ({ te: (key: string) => key }));

vi.mock('@electron/config', () => ({ config: mocks.config }));

const { activateApplicationMenuItem, decodeApplicationMenuItemQuery, setupMenu, setMenuDocumentState, refreshMenu } =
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

function getFileMenuSubmenu(template: IMenuItemLike[]) {
    const fileMenu = template.find((item) => item.label === 'menu.file');
    return Array.isArray(fileMenu?.submenu) ? fileMenu.submenu : [];
}

function getEditMenuSubmenu(template: IMenuItemLike[]) {
    const editMenu = template.find((item) => item.label === 'menu.edit');
    return Array.isArray(editMenu?.submenu) ? editMenu.submenu : [];
}

function getPagesMenuSubmenu(template: IMenuItemLike[]) {
    const pagesMenu = template.find((item) => item.label === 'menu.pages');
    return Array.isArray(pagesMenu?.submenu) ? pagesMenu.submenu : [];
}

function closeFixtureWindows() {
    mocks.focusWindow(null);
    for (const window of mocks.windows.splice(0)) {
        if (!window.isDestroyed()) {
            window.close();
        }
    }
}

describe('menu per-window document state', () => {
    beforeEach(() => {
        vi.useFakeTimers();
        vi.clearAllMocks();
        mocks.windows.length = 0;
        mocks.focusWindow(null);
    });

    afterEach(() => {
        closeFixtureWindows();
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
        expect(activateApplicationMenuItem({ accelerator: 'CmdOrCtrl+S' })).toMatchObject({
            activated: true,
            windowId: secondWindow.id,
        });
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

    it('reflects the open text pane in Scan & OCR and sends its toggle to the document window', () => {
        const window = mocks.createWindow(1, 'Window');
        mocks.windows.push(window);
        mocks.focusWindow(window);
        setupMenu();
        setMenuDocumentState(1, { hasDocument: true, canSave: false, supportsTextReview: true, showTextReview: true });
        const view = getLastMenuTemplate().find((item) => item.label === 'toolbar.scanAndOcr');
        const review = Array.isArray(view?.submenu) ? view.submenu.find((item: IMenuItemLike) => item.id === 'text-review') : undefined;
        expect(review).toMatchObject({ type: 'checkbox', checked: true, enabled: true });
        review.click({}, window);
        expect(window.webContents.send).toHaveBeenCalledWith('menu:toggleTextReview');
    });

    it('routes the native scan and page commands to the selected window and keeps OCR progress reachable', () => {
        const window = mocks.createWindow(1, 'Window');
        mocks.windows.push(window);
        mocks.focusWindow(window);
        setupMenu();
        setMenuDocumentState(1, { hasDocument: true, canSave: false, canOpenOcr: true, canOpenScanCleanup: true });
        for (const [id, channel] of [
            ['ocr', 'menu:openOcr'],
            ['scan-cleanup', 'menu:openScanCleanup'],
            ['crop', 'menu:crop'],
            ['number-pages', 'menu:numberPages'],
        ] as const) {
            expect(activateApplicationMenuItem({ id })).toMatchObject({ activated: true });
            expect(window.webContents.send).toHaveBeenLastCalledWith(channel);
        }
        setMenuDocumentState(1, { hasDocument: true, canSave: false, canOpenOcr: true, canOpenScanCleanup: false, canMutatePages: false });
        expect(activateApplicationMenuItem({ id: 'ocr' })).toMatchObject({ activated: true });
        expect(activateApplicationMenuItem({ id: 'scan-cleanup' })).toMatchObject({ activated: false, reason: 'disabled' });
        expect(activateApplicationMenuItem({ id: 'crop' })).toMatchObject({ activated: false, reason: 'disabled' });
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
        expect(getFileMenuSubmenu(getLastMenuTemplate()).find((item: IMenuItemLike) => item.label === 'menu.exportDocx')).toMatchObject({
            enabled: true,
        });

        setMenuDocumentState(1, {
            hasDocument: true,
            canSave: false,
            supportsExportDocx: true,
            canExportDocx: true,
            isExportingDocx: true,
        });
        expect(
            getFileMenuSubmenu(getLastMenuTemplate()).find((item: IMenuItemLike) => item.label === 'toolbar.cancelDocxExport'),
        ).toMatchObject({
            enabled: true,
        });
    });
});

describe('automation menu item activation', () => {
    beforeEach(() => {
        vi.clearAllMocks();
        mocks.windows.length = 0;
        mocks.focusWindow(null);
        mocks.config.isMac = false;
    });

    afterEach(closeFixtureWindows);

    it.each([false, true])('runs the item a key resolves to in the first window when none is focused (macOS %s)', (isMac) => {
        mocks.config.isMac = isMac;
        const firstWindow = mocks.createWindow(1, 'First');
        const secondWindow = mocks.createWindow(2, 'Second');
        mocks.windows.push(firstWindow, secondWindow);
        setupMenu();
        setMenuDocumentState(1, true);
        const closeWindow = vi.spyOn(firstWindow, 'close');

        // On macOS Window > Close also has Cmd+W; File > Close Tab comes first.
        expect(activateApplicationMenuItem({ accelerator: 'CmdOrCtrl+W' })).toEqual({
            activated: true,
            label: 'menu.closeTab',
            windowId: 1,
        });
        expect(firstWindow.webContents.send).toHaveBeenCalledWith('menu:closeTab');
        expect(secondWindow.webContents.send).not.toHaveBeenCalled();
        expect(closeWindow).not.toHaveBeenCalled();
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

        expect(activateApplicationMenuItem({ accelerator: 'Ctrl+W' })).toEqual({
            activated: false,
            reason: 'disabled',
            label: 'menu.closeTab',
        });
        expect(activateApplicationMenuItem({ accelerator: 'Ctrl+Alt+F12' })).toEqual({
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
        expect(activateApplicationMenuItem({ accelerator: 'Cmd+W' })).toMatchObject({
            activated: true,
            windowId: 1,
        });
        expect(closeWindow).toHaveBeenCalledOnce();
        expect(window.webContents.send).not.toHaveBeenCalled();
    });

    it('accepts a query naming exactly one of id or accelerator', () => {
        expect(decodeApplicationMenuItemQuery({ id: 'new-pane-right' })).toEqual({ id: 'new-pane-right' });
        expect(() =>
            decodeApplicationMenuItemQuery({
                id: 'new-pane-right',
                accelerator: 'Ctrl+W',
            }),
        ).toThrow();
        expect(() => decodeApplicationMenuItemQuery({ id: '' })).toThrow();
        expect(() => decodeApplicationMenuItemQuery('Ctrl+W')).toThrow();
    });
});
