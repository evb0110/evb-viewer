import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { mkdtempSync, rmSync, writeFileSync } from 'fs';
import { join, resolve } from 'path';
import { tmpdir } from 'os';

const mocks = vi.hoisted(() => ({
    fromWebContents: vi.fn<() => { setTitle: (title: string) => void } | null>(() => null),
    refreshMenu: vi.fn(),
    showItemInFolder: vi.fn(),
    resolveAllowedReadPath: vi.fn(async () => null),
}));

vi.mock('electron', () => ({
    app: {
        getPath: vi.fn(() => tmpdir()),
        isPackaged: false,
    },
    BrowserWindow: {
        fromWebContents: mocks.fromWebContents,
        getAllWindows: vi.fn(() => []),
        getFocusedWindow: vi.fn(() => null),
    },
    dialog: {
        showOpenDialog: vi.fn(),
        showSaveDialog: vi.fn(),
    },
    shell: { showItemInFolder: mocks.showItemInFolder },
}));

vi.mock('@electron/menu', () => ({
    refreshMenu: mocks.refreshMenu,
    updateRecentFilesMenu: vi.fn(),
}));

vi.mock('@electron/utils/pathValidator', async (importOriginal) => ({
    ...(await importOriginal<typeof import('@electron/utils/pathValidator')>()),
    resolveAllowedReadPath: mocks.resolveAllowedReadPath,
}));

vi.mock('@electron/utils/createLogger', () => ({
    createLogger: () => ({
        debug: vi.fn(),
        error: vi.fn(),
        info: vi.fn(),
        warn: vi.fn(),
    }),
}));

describe('documents show item in folder', () => {
    let tempRoot = '';

    beforeEach(() => {
        vi.resetModules();
        vi.clearAllMocks();
        tempRoot = mkdtempSync(join(tmpdir(), 'evb-show-folder-test-'));
    });

    afterEach(() => {
        rmSync(tempRoot, {
            force: true,
            recursive: true,
        });
    });

    it('reveals paths trusted by the open-path capability', async () => {
        const filePath = join(tempRoot, 'opened.pdf');
        writeFileSync(filePath, new Uint8Array([1]));

        const { allowOpenPathForOwnerId } = await import('@electron/file-access/openPathCapabilities');
        const { handleShowItemInFolder } = await import('@electron/features/documents/main/documentWindowHandlers');

        allowOpenPathForOwnerId(filePath);

        await expect(handleShowItemInFolder({}, filePath)).resolves.toBe(true);

        expect(mocks.showItemInFolder).toHaveBeenCalledWith(resolve(filePath));
    });

    it('does not reveal arbitrary existing paths without a capability', async () => {
        const filePath = join(tempRoot, 'untrusted.pdf');
        writeFileSync(filePath, new Uint8Array([1]));

        const { handleShowItemInFolder } = await import('@electron/features/documents/main/documentWindowHandlers');

        await expect(handleShowItemInFolder({}, filePath)).resolves.toBe(false);

        expect(mocks.showItemInFolder).not.toHaveBeenCalled();
    });

    it('preserves trailing spaces when revealing a granted path even if a trimmed sibling exists', async () => {
        if (process.platform === 'win32') {
            return;
        }
        const trimmedPath = join(tempRoot, 'Report.docx');
        const spacedPath = join(tempRoot, 'Report.docx ');
        writeFileSync(trimmedPath, new Uint8Array([1]));
        writeFileSync(spacedPath, new Uint8Array([2]));
        // Even if the temp-directory resolver would normalize to the trimmed sibling, the explicit grant wins.
        mocks.resolveAllowedReadPath.mockResolvedValueOnce(resolve(trimmedPath) as never);

        const { allowRevealPathForOwnerId } = await import('@electron/file-access/openPathCapabilities');
        const { handleShowItemInFolder } = await import('@electron/features/documents/main/documentWindowHandlers');

        allowRevealPathForOwnerId(spacedPath);

        await expect(handleShowItemInFolder({}, spacedPath)).resolves.toBe(true);
        expect(mocks.showItemInFolder).toHaveBeenCalledWith(resolve(spacedPath));
    });
});
