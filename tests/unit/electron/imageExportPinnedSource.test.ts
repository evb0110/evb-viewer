import { EventEmitter } from 'node:events';
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'fs';
import { tmpdir } from 'os';
import { join } from 'path';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

interface ITestSender extends EventEmitter {
    id: number;
    isDestroyed: () => boolean;
    send: ReturnType<typeof vi.fn>;
}

function createSender(id: number): ITestSender {
    return Object.assign(new EventEmitter(), {
        id,
        isDestroyed: () => false,
        send: vi.fn(),
    });
}

const SOURCE_BYTES = '%PDF-1.4\n1 0 obj\n<< /Type /Catalog >>\nendobj\ntrailer\n<< /Root 1 0 R >>\n%%EOF';

describe('image export sources and cancellation in main', () => {
    const originalAppStateDir = process.env.EVB_APP_STATE_DIR;
    let tempRoot = '';
    const showSaveDialog = vi.fn();
    const exportPdfPagesAsImages = vi.fn();
    const exportPdfAsMultiPageTiff = vi.fn();

    beforeEach(() => {
        vi.resetModules();
        tempRoot = mkdtempSync(join(tmpdir(), 'evb-image-export-pin-test-'));
        process.env.EVB_APP_STATE_DIR = join(tempRoot, 'app-state');
        vi.doMock('electron', () => ({
            app: { getPath: () => tempRoot },
            BrowserWindow: { fromWebContents: () => null },
            dialog: { showSaveDialog },
            screen: {},
            webContents: { fromId: () => undefined },
        }));
        vi.doMock('@electron/features/image-export/main/export', () => ({
            exportPdfAsMultiPageTiff,
            exportPdfPagesAsImages,
            getPdfPageCount: vi.fn(async () => 1),
            IMAGE_EXPORT_ROLLBACK_ERROR_NAME: 'ImageExportRollbackError',
            validateImageExportPath: (path: string) => path,
        }));
    });

    afterEach(async () => {
        const { setDocumentStoreRootForTests } = await import('@electron/file-access/documentStore');
        await setDocumentStoreRootForTests(null);
        vi.doUnmock('electron');
        vi.doUnmock('@electron/features/image-export/main/export');
        showSaveDialog.mockReset();
        exportPdfPagesAsImages.mockReset();
        exportPdfAsMultiPageTiff.mockReset();
        if (originalAppStateDir === undefined) {
            delete process.env.EVB_APP_STATE_DIR;
        } else {
            process.env.EVB_APP_STATE_DIR = originalAppStateDir;
        }
        rmSync(tempRoot, { force: true, recursive: true });
    });

    async function openPinnedDocument() {
        const { getAppTempDirPath } = await import('@electron/utils/appTempDir');
        const store = await import('@electron/file-access/documentStore');
        await store.setDocumentStoreRootForTests(join(getAppTempDirPath(), 'document-store'));
        const sourcePdf = join(tempRoot, 'source.pdf');
        writeFileSync(sourcePdf, SOURCE_BYTES);
        const entry = await store.openDocumentFromFile(sourcePdf, { ownerWebContentsId: 7 });
        const pinnedRef = await store.pinOpenDocumentRevision(entry.ref, store.documentRevisionToken(entry), 7);
        return { store, entry, pinnedRef };
    }

    it("accepts the window's working copy and its own pins, and refuses other paths and other windows' pins", async () => {
        const { store, entry, pinnedRef } = await openPinnedDocument();
        const { validatePdfWorkingCopyRef } = await import('@electron/features/image-export/main/ipc');

        expect(validatePdfWorkingCopyRef(entry.ref, 7)).toBe(entry.ref);
        expect(validatePdfWorkingCopyRef(pinnedRef, 7)).toBe(pinnedRef);
        expect(() => validatePdfWorkingCopyRef(pinnedRef, 8)).toThrow('Path is not a managed working copy');
        expect(() => validatePdfWorkingCopyRef(join(tempRoot, 'source.pdf'), 7)).toThrow('Path is not a managed working copy');
        expect(() => validatePdfWorkingCopyRef(join(tempRoot, 'pinned-revisions', 'forged.pdf'), 7)).toThrow(
            'Path is not a managed working copy',
        );

        await store.releasePinnedDocumentRevision(pinnedRef, 7);
        expect(() => validatePdfWorkingCopyRef(pinnedRef, 7)).toThrow('Path is not a managed working copy');
    });

    it('renders an export from the bytes of the pinned revision', async () => {
        const { pinnedRef } = await openPinnedDocument();
        const { handlePdfExportImages } = await import('@electron/features/image-export/main/ipc');
        const sender = createSender(7);
        const target = join(tempRoot, 'out', 'page.jpg');
        showSaveDialog.mockResolvedValue({ canceled: false, filePath: target });
        let readBytes = '';
        exportPdfPagesAsImages.mockImplementation(async (physicalReadPath: string) => {
            readBytes = readFileSync(physicalReadPath, 'utf8');
            return [target];
        });

        await expect(
            handlePdfExportImages({ sender: sender as never, senderId: 7, parentWindow: null }, pinnedRef, undefined, 'export-pinned'),
        ).resolves.toEqual({ success: true, outputPaths: [target] });
        expect(readBytes).toBe(SOURCE_BYTES);
    });

    it("cancels only the sender's own export request", async () => {
        const { pinnedRef } = await openPinnedDocument();
        const { cancelImageExport, handlePdfExportImages } = await import('@electron/features/image-export/main/ipc');
        const sender = createSender(7);
        const otherSender = createSender(8);
        const dialogResult = Promise.withResolvers<{ canceled: boolean; filePath: string }>();
        showSaveDialog.mockReturnValue(dialogResult.promise);

        const exporting = handlePdfExportImages(
            { sender: sender as never, senderId: 7, parentWindow: null },
            pinnedRef,
            undefined,
            'export-cancel',
        );
        await vi.waitFor(() => {
            expect(showSaveDialog).toHaveBeenCalledOnce();
        });

        expect(cancelImageExport(otherSender as never, 'export-cancel')).toEqual({ canceled: false });
        expect(cancelImageExport(sender as never, 'export-other')).toEqual({ canceled: false });
        expect(cancelImageExport(sender as never, 'export-cancel')).toEqual({ canceled: true });

        dialogResult.resolve({ canceled: false, filePath: join(tempRoot, 'out', 'page.jpg') });
        await expect(exporting).resolves.toEqual({ success: false, canceled: true });
        expect(exportPdfPagesAsImages).not.toHaveBeenCalled();
    });

    it('rejects late Cancel once publication commit starts and completes with outputPaths instead of canceled: true', async () => {
        const { pinnedRef } = await openPinnedDocument();
        const { cancelImageExport, handlePdfExportImages } = await import('@electron/features/image-export/main/ipc');
        const sender = createSender(7);
        const target = join(tempRoot, 'out', 'page.jpg');
        showSaveDialog.mockResolvedValue({ canceled: false, filePath: target });
        const enteredCommit = Promise.withResolvers<void>();
        const finishCommit = Promise.withResolvers<void>();
        let observedSignalAbortedDuringCommit = false;
        exportPdfPagesAsImages.mockImplementation(
            async (
                _physicalReadPath: string,
                _outputPath: string,
                options?: { signal?: AbortSignal; beforePublish?: () => Promise<void> | void },
            ) => {
                await options?.beforePublish?.();
                enteredCommit.resolve();
                await finishCommit.promise;
                observedSignalAbortedDuringCommit = options?.signal?.aborted === true;
                return [target];
            },
        );

        const exporting = handlePdfExportImages(
            { sender: sender as never, senderId: 7, parentWindow: null },
            pinnedRef,
            undefined,
            'export-commit',
        );
        await enteredCommit.promise;

        // A late Cancel during irreversible publication commit must be refused.
        expect(cancelImageExport(sender as never, 'export-commit')).toEqual({ canceled: false });
        finishCommit.resolve();

        await expect(exporting).resolves.toEqual({ success: true, outputPaths: [target] });
        expect(observedSignalAbortedDuringCommit).toBe(false);
        expect(sender.send).toHaveBeenCalledWith(
            expect.any(String),
            expect.objectContaining({
                requestId: 'export-commit',
                format: 'images',
                phase: 'committing',
            }),
        );
    });

    it('grants reveal capability to the exporting window for exported images and multi-page TIFFs', async () => {
        const { pinnedRef } = await openPinnedDocument();
        const { handlePdfExportImages, handlePdfExportMultiPageTiff } = await import('@electron/features/image-export/main/ipc');
        const { requireRevealPath } = await import('@electron/file-access/openPathCapabilities');
        const sender = createSender(7);
        const outDir = join(tempRoot, 'out');
        mkdirSync(outDir, { recursive: true });

        const firstImage = join(outDir, 'page-1.jpg');
        const secondImage = join(outDir, 'page-2.jpg');
        showSaveDialog.mockResolvedValueOnce({ canceled: false, filePath: firstImage });
        exportPdfPagesAsImages.mockImplementationOnce(async () => {
            writeFileSync(firstImage, 'img1');
            writeFileSync(secondImage, 'img2');
            return [firstImage, secondImage];
        });

        await expect(
            handlePdfExportImages({ sender: sender as never, senderId: 7, parentWindow: null }, pinnedRef, undefined, 'export-reveal-img'),
        ).resolves.toEqual({ success: true, outputPaths: [firstImage, secondImage] });
        expect(requireRevealPath(firstImage, sender as never)).toBeTruthy();
        expect(() => requireRevealPath(firstImage, 8)).toThrow('Path not allowed');

        const tiffPath = join(outDir, 'pages.tiff');
        showSaveDialog.mockResolvedValueOnce({ canceled: false, filePath: tiffPath });
        exportPdfAsMultiPageTiff.mockImplementationOnce(async () => {
            writeFileSync(tiffPath, 'tiff');
            return [tiffPath];
        });

        await expect(
            handlePdfExportMultiPageTiff(
                { sender: sender as never, senderId: 7, parentWindow: null },
                pinnedRef,
                undefined,
                'export-reveal-tiff',
            ),
        ).resolves.toEqual({ success: true, outputPath: tiffPath, outputPaths: [tiffPath] });
        expect(requireRevealPath(tiffPath, sender as never)).toBeTruthy();
        expect(() => requireRevealPath(tiffPath, 8)).toThrow('Path not allowed');
    });
});
