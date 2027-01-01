import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { requireDocumentRef } from '@contracts/documentRef';
import { requireDocumentRevisionToken } from '@contracts/documentRevision';
import { requirePageNumber } from '@contracts/pageNumbers';

describe('browserPlatformApi lazy capability loading', () => {
    beforeEach(() => {
        vi.resetModules();
        vi.restoreAllMocks();
        vi.unstubAllGlobals();
    });

    afterEach(() => {
        vi.unstubAllGlobals();
        vi.doUnmock('@app/platform/browser-api/browserOcrCapability');
        vi.doUnmock('@app/platform/browser-api/browserScanCleanupCapability');
        vi.doUnmock('@app/platform/browser-api/browserDjvuCapability');
        vi.doUnmock('@app/platform/browser-api/createBrowserSearchCapability');
        vi.doUnmock('@app/platform/browser-api/createBrowserDocumentsFileCapability');
        vi.doUnmock('@app/platform/browser-api/createBrowserPageOpsCapability');
        vi.doUnmock('@app/platform/browser-api/browserFilePickerAdapter');
        vi.doUnmock('@app/platform/browser-api/optimizeBrowserPdfAsCopy');
        vi.doUnmock('@app/platform/browser-api/browserWorkingCopyService');
        vi.doUnmock('@app/platform/browser-api/browserDjvuComponents');
        vi.doUnmock('@app/platform/browserDocumentStore');
    });

    it('invokes file pickers, export choosers, and capture synchronously with one capture-handle owner', async () => {
        let userActivationActive = false;
        const requireActivation = (action: string) => {
            if (!userActivationActive) {
                throw new DOMException(`${action} requires transient user activation`, 'SecurityError');
            }
        };

        const pickFilesMock = vi.fn(() => {
            requireActivation('pickFiles');
            return Promise.resolve([]);
        });
        const pickSingleFileMock = vi.fn(() => {
            requireActivation('pickSingleFile');
            return Promise.resolve(null);
        });
        const pickSaveTargetMock = vi.fn(() => {
            requireActivation('pickSaveTarget');
            return Promise.resolve({ canceled: true, fileName: '', handle: null });
        });
        const showDirectoryPickerMock = vi.fn(() => {
            requireActivation('showDirectoryPicker');
            return Promise.reject(new DOMException('Dismissed', 'AbortError'));
        });
        let registeredCaptureHandle: string | null = null;
        const setCaptureHandleConfigMock = vi.fn((config: { handle: string }) => {
            registeredCaptureHandle = config.handle;
        });
        let prepareFrameReached = false;
        const getDisplayMediaMock = vi.fn(() => {
            requireActivation('getDisplayMedia');
            const fakeTrack = {
                readyState: 'live',
                muted: false,
                stop: vi.fn(),
                addEventListener: vi.fn(),
                removeEventListener: vi.fn(),
                getSettings: () => ({ displaySurface: 'browser', width: 10, height: 10 }),
                getCaptureHandle: () => ({ handle: registeredCaptureHandle, origin: 'https://viewer.example' }),
                applyConstraints: vi.fn().mockResolvedValue(undefined),
                cropTo: vi.fn().mockResolvedValue(undefined),
            };
            return Promise.resolve({
                getAudioTracks: () => [],
                getVideoTracks: () => [fakeTrack],
                getTracks: () => [fakeTrack],
            });
        });

        vi.doMock('@app/platform/browser-api/browserFilePickerAdapter', () => ({
            BrowserFileWriteOutcomeError: class extends Error {},
            configureBrowserFilePickerMessages: vi.fn(),
            openBrowserOutputSink: vi.fn(),
            pickFiles: pickFilesMock,
            pickSingleFile: pickSingleFileMock,
            pickSaveTarget: pickSaveTargetMock,
            saveBytesToPickerOrDownload: vi.fn(),
            writeBytesToHandle: vi.fn(),
        }));
        vi.doMock('@app/platform/browser-api/optimizeBrowserPdfAsCopy', () => ({
            optimizeBrowserPdfAsCopy: vi.fn().mockResolvedValue({ canceled: true }),
        }));
        vi.doMock('@app/platform/browser-api/createBrowserDocumentsFileCapability', () => ({
            createBrowserCombinedPdfFromPaths: vi.fn(),
            createBrowserDocumentsFileCapability: vi.fn(() => ({})),
        }));
        vi.doMock('@app/platform/browser-api/createBrowserPageOpsCapability', () => ({
            createBrowserPageOpsCapability: vi.fn(() => ({})),
        }));
        vi.doMock('@app/platform/browser-api/browserWorkingCopyService', () => ({
            repairBrowserWorkingCopy: vi.fn(),
        }));
        vi.stubGlobal('location', new URL('https://viewer.example/'));
        vi.stubGlobal('window', { showDirectoryPicker: showDirectoryPickerMock });
        vi.stubGlobal('CropTarget', { fromElement: vi.fn() });
        vi.stubGlobal('ImageCapture', class {});
        vi.stubGlobal('navigator', {
            language: 'en-US',
            mediaDevices: {
                setCaptureHandleConfig: setCaptureHandleConfigMock,
                getSupportedConstraints: () => ({ resizeMode: true }),
                getDisplayMedia: getDisplayMediaMock,
            },
        });

        const { browserPlatformApi } = await import('@app/platform/browserPlatformApi');
        const docRef = requireDocumentRef('browser://documents/a/spec.pdf');

        // Helper simulates a click whose transient user activation expires immediately after the synchronous call stack.
        async function runWithSyncActivation<T>(fn: () => Promise<T>): Promise<T> {
            userActivationActive = true;
            const promise = fn();
            userActivationActive = false;
            return promise;
        }

        await expect(runWithSyncActivation(() => browserPlatformApi.documentPicker.openDocumentDialog())).resolves.toBeNull();
        await expect(runWithSyncActivation(() => browserPlatformApi.documentPicker.openCombineDialog())).resolves.toBeNull();
        await expect(runWithSyncActivation(() => browserPlatformApi.documentPicker.openImageDialog())).resolves.toBeNull();
        await expect(runWithSyncActivation(() => browserPlatformApi.documentFiles.savePdfDialog('report.pdf'))).resolves.toBeNull();
        await expect(runWithSyncActivation(() => browserPlatformApi.documentFiles.saveDocxAs(docRef))).resolves.toBeNull();
        await expect(runWithSyncActivation(() => browserPlatformApi.documentFiles.prepareOptimizePdfAsCopy!(docRef))).resolves.toBeNull();
        await expect(
            runWithSyncActivation(() => browserPlatformApi.documentFiles.optimizePdfAsCopy!(docRef, { preset: 'lossless' })),
        ).resolves.toEqual({ canceled: true });
        await expect(runWithSyncActivation(() => browserPlatformApi.pageOps.insert(docRef, 2, 1))).resolves.toEqual({
            success: false,
            canceled: true,
        });
        await expect(runWithSyncActivation(() => browserPlatformApi.pageOps.extract(docRef, [1]))).resolves.toEqual({
            success: false,
            canceled: true,
        });
        // Cold image export (1 page -> save picker, multi-page -> directory picker) and TIFF export preserve activation.
        await expect(
            runWithSyncActivation(() => browserPlatformApi.imageExport.exportPdfToImages(docRef, [requirePageNumber(1)])),
        ).resolves.toEqual({ success: false, canceled: true });
        await expect(
            runWithSyncActivation(() =>
                browserPlatformApi.imageExport.exportPdfToImages(docRef, [requirePageNumber(1), requirePageNumber(2)]),
            ),
        ).resolves.toEqual({ success: false, canceled: true });
        await expect(
            runWithSyncActivation(() => browserPlatformApi.imageExport.exportPdfToMultiPageTiff(docRef, [requirePageNumber(1)])),
        ).resolves.toEqual({ success: false, canceled: true });
        await expect(runWithSyncActivation(() => browserPlatformApi.imageExport.exportPdfToMultiPageTiff(docRef))).resolves.toEqual({
            success: false,
            canceled: true,
        });

        // Capture handle was registered once by the single owner, so snips after image export pass source assertion.
        expect(setCaptureHandleConfigMock).toHaveBeenCalledTimes(1);
        const stopAtPrepareFrame = new DOMException('Reached prepareFrame', 'AbortError');
        await expect(
            runWithSyncActivation(() =>
                browserPlatformApi.imageExport.captureCurrentView(
                    {
                        x: 0,
                        y: 0,
                        width: 10,
                        height: 10,
                        viewportWidth: 100,
                        viewportHeight: 100,
                        pixelRatio: 1,
                    },
                    {
                        target: { isConnected: true } as Element,
                        signal: new AbortController().signal,
                        assertCurrent: () => undefined,
                        prepareFrame: () => {
                            prepareFrameReached = true;
                            return Promise.reject(stopAtPrepareFrame);
                        },
                        cancel: () => undefined,
                    },
                ),
            ),
        ).rejects.toBe(stopAtPrepareFrame);
        expect(prepareFrameReached).toBe(true);

        expect(pickFilesMock).toHaveBeenCalledTimes(3);
        expect(pickSingleFileMock).toHaveBeenCalledTimes(1);
        expect(pickSaveTargetMock).toHaveBeenCalledTimes(7);
        expect(showDirectoryPickerMock).toHaveBeenCalledTimes(2);
        expect(getDisplayMediaMock).toHaveBeenCalledTimes(1);
    });

    it('cancels queued delete, cold insert, and cold extract before page-ops chunk finishes loading without dispatching', async () => {
        const pageOpsImportGate = Promise.withResolvers<void>();
        const pageOpsLoaded = Promise.withResolvers<void>();
        const pickerFilesGate = Promise.withResolvers<Array<{ file: File; handle: null }>>();
        const saveTargetGate = Promise.withResolvers<{ canceled: boolean; fileName: string; handle: null }>();
        const realDelete = vi.fn().mockResolvedValue({ success: true, pageCount: 1 });
        const realInsertFile = vi.fn().mockResolvedValue({ success: true, pageCount: 4 });
        const realExtract = vi.fn().mockResolvedValue({ success: true, destPath: 'browser://documents/out/extract.pdf' });
        const realCancelActive = vi.fn().mockResolvedValue({ canceled: 0, committing: 0 });

        vi.doMock('@app/platform/browser-api/browserFilePickerAdapter', () => ({
            BrowserFileWriteOutcomeError: class extends Error {},
            configureBrowserFilePickerMessages: vi.fn(),
            openBrowserOutputSink: vi.fn(),
            pickFiles: vi.fn(() => pickerFilesGate.promise),
            pickSingleFile: vi.fn(),
            pickSaveTarget: vi.fn(() => saveTargetGate.promise),
            saveBytesToPickerOrDownload: vi.fn(),
            writeBytesToHandle: vi.fn(),
        }));
        vi.doMock('@app/platform/browser-api/createBrowserDocumentsFileCapability', () => ({
            createBrowserCombinedPdfFromPaths: vi.fn(),
            createBrowserDocumentsFileCapability: vi.fn(() => ({})),
        }));
        vi.doMock('@app/platform/browser-api/browserWorkingCopyService', () => ({
            repairBrowserWorkingCopy: vi.fn(),
        }));
        vi.doMock('@app/platform/browser-api/createBrowserPageOpsCapability', async () => {
            await pageOpsImportGate.promise;
            return {
                createBrowserPageOpsCapability: () => {
                    pageOpsLoaded.resolve();
                    return {
                        delete: realDelete,
                        insertFile: realInsertFile,
                        extract: realExtract,
                        cancelActive: realCancelActive,
                    };
                },
            };
        });

        const { browserPlatformApi } = await import('@app/platform/browserPlatformApi');
        const docRef = requireDocumentRef('browser://documents/a/book.pdf');

        // Start delete, cold insert (pending picker + import), and cold extract (pending picker + import).
        const deletePromise = browserPlatformApi.pageOps.delete(docRef, [2], 3);
        const insertPromise = browserPlatformApi.pageOps.insert(docRef, 3, 1);
        const extractPromise = browserPlatformApi.pageOps.extract(docRef, [1]);

        // Cancel all three while both pickers and the page-ops import are still pending.
        await expect(browserPlatformApi.pageOps.cancelActive(docRef)).resolves.toEqual({
            canceled: 3,
            committing: 0,
        });
        await expect(deletePromise).resolves.toEqual({ success: false, canceled: true });
        await expect(insertPromise).resolves.toEqual({ success: false, canceled: true });
        await expect(extractPromise).resolves.toEqual({ success: false, canceled: true });

        // Resolve the pickers and chunk import; none of the canceled operations may dispatch.
        pickerFilesGate.resolve([{ file: new File([new Uint8Array([37, 80, 68, 70])], 'extra.pdf'), handle: null }]);
        saveTargetGate.resolve({ canceled: false, fileName: 'book-extract.pdf', handle: null });
        pageOpsImportGate.resolve();
        await pageOpsLoaded.promise;
        await expect(browserPlatformApi.pageOps.cancelActive(docRef)).resolves.toEqual({ canceled: 0, committing: 0 });
        expect(realCancelActive).toHaveBeenCalledWith(docRef);
        expect(realDelete).not.toHaveBeenCalled();
        expect(realInsertFile).not.toHaveBeenCalled();
        expect(realExtract).not.toHaveBeenCalled();
    });

    it('forwards getPdfPageDisplayList lazily and rejects pre-aborted signals without loading file capability', async () => {
        const getPdfPageDisplayList = vi.fn().mockResolvedValue({ commands: [] });
        const createFileCapability = vi.fn(() => ({ getPdfPageDisplayList }));
        vi.doMock('@app/platform/browser-api/createBrowserDocumentsFileCapability', () => ({
            createBrowserCombinedPdfFromPaths: vi.fn(),
            createBrowserDocumentsFileCapability: createFileCapability,
        }));

        const { browserPlatformApi } = await import('@app/platform/browserPlatformApi');
        const docRef = requireDocumentRef('browser://documents/a/display.pdf');
        const token = requireDocumentRevisionToken('drt1:lazy-display');

        const preAborted = new AbortController();
        preAborted.abort();
        await expect(
            browserPlatformApi.documentFiles.getPdfPageDisplayList(docRef, {
                expectedDocumentRevisionToken: token,
                pageNumber: 1,
                signal: preAborted.signal,
            }),
        ).rejects.toMatchObject({ name: 'AbortError' });
        expect(createFileCapability).not.toHaveBeenCalled();

        await expect(
            browserPlatformApi.documentFiles.getPdfPageDisplayList(docRef, {
                expectedDocumentRevisionToken: token,
                pageNumber: 2,
            }),
        ).resolves.toEqual({ commands: [] });
        expect(createFileCapability).toHaveBeenCalledOnce();
        expect(getPdfPageDisplayList).toHaveBeenCalledWith(docRef, {
            expectedDocumentRevisionToken: token,
            pageNumber: 2,
        });
    });

    it('forwards getPdfPageImage lazily and rejects pre-aborted signals without loading file capability', async () => {
        const samplePixels = new Uint8Array([255, 0, 0, 255]);
        const getPdfPageImage = vi.fn().mockResolvedValue({ pixels: samplePixels });
        const createFileCapability = vi.fn(() => ({ getPdfPageImage }));
        vi.doMock('@app/platform/browser-api/createBrowserDocumentsFileCapability', () => ({
            createBrowserCombinedPdfFromPaths: vi.fn(),
            createBrowserDocumentsFileCapability: createFileCapability,
        }));

        const { browserPlatformApi } = await import('@app/platform/browserPlatformApi');
        const docRef = requireDocumentRef('browser://documents/a/image.pdf');
        const token = requireDocumentRevisionToken('drt1:lazy-image');
        const request = { pageNumber: 1, resource: 'Im0', width: 1, height: 1 };

        const preAborted = new AbortController();
        preAborted.abort();
        await expect(
            browserPlatformApi.documentFiles.getPdfPageImage(docRef, {
                expectedDocumentRevisionToken: token,
                request,
                signal: preAborted.signal,
            }),
        ).rejects.toMatchObject({ name: 'AbortError' });
        expect(createFileCapability).not.toHaveBeenCalled();

        await expect(
            browserPlatformApi.documentFiles.getPdfPageImage(docRef, {
                expectedDocumentRevisionToken: token,
                request,
            }),
        ).resolves.toEqual({ pixels: samplePixels });
        expect(createFileCapability).toHaveBeenCalledOnce();
        expect(getPdfPageImage).toHaveBeenCalledWith(docRef, {
            expectedDocumentRevisionToken: token,
            request,
        });
    });

    it('forwards getPdfViewerData lazily and rejects pre-aborted signals without loading file capability', async () => {
        const getPdfViewerData = vi.fn().mockResolvedValue({ kind: 'document', pageCount: 2, hasLabels: false, hasDestinations: false });
        const createFileCapability = vi.fn(() => ({ getPdfViewerData }));
        vi.doMock('@app/platform/browser-api/createBrowserDocumentsFileCapability', () => ({
            createBrowserCombinedPdfFromPaths: vi.fn(),
            createBrowserDocumentsFileCapability: createFileCapability,
        }));

        const { browserPlatformApi } = await import('@app/platform/browserPlatformApi');
        const docRef = requireDocumentRef('browser://documents/a/viewer.pdf');
        const token = requireDocumentRevisionToken('drt1:lazy-viewer');
        const query = { kind: 'document' as const };
        const callGetPdfViewerData = (
            browserPlatformApi.documentFiles as unknown as {
                getPdfViewerData: (
                    path: typeof docRef,
                    options: { expectedDocumentRevisionToken: typeof token; query: typeof query; signal?: AbortSignal },
                ) => Promise<unknown>;
            }
        ).getPdfViewerData;

        const preAborted = new AbortController();
        preAborted.abort();
        await expect(
            callGetPdfViewerData(docRef, {
                expectedDocumentRevisionToken: token,
                query,
                signal: preAborted.signal,
            }),
        ).rejects.toMatchObject({ name: 'AbortError' });
        expect(createFileCapability).not.toHaveBeenCalled();

        await expect(
            callGetPdfViewerData(docRef, {
                expectedDocumentRevisionToken: token,
                query,
            }),
        ).resolves.toEqual({ kind: 'document', pageCount: 2, hasLabels: false, hasDestinations: false });
        expect(createFileCapability).toHaveBeenCalledOnce();
        expect(getPdfViewerData).toHaveBeenCalledWith(docRef, {
            expectedDocumentRevisionToken: token,
            query,
        });
    });

    it('pins picked documents with withPendingOpen during openDocumentDialog', async () => {
        const lockedRef = requireDocumentRef('browser://documents/a/locked.pdf');
        const withPendingOpen = vi.fn(
            async (_paths: string[], run: () => Promise<unknown>, _keepOpen?: (result: { kind?: string } | null) => boolean) => run(),
        );
        vi.doMock('@app/platform/browser-api/browserFilePickerAdapter', () => ({
            configureBrowserFilePickerMessages: vi.fn(),
            pickFiles: vi.fn(async () => [{ file: new File(['%PDF'], 'locked.pdf', { type: 'application/pdf' }), handle: null }]),
            pickSingleFile: vi.fn(),
            pickSaveTarget: vi.fn(),
            saveBytesToPickerOrDownload: vi.fn(),
            writeBytesToHandle: vi.fn(),
        }));
        vi.doMock('@app/platform/browserDocumentStore', () => ({
            browserDocumentStore: {
                onDocumentRecordRemoved: vi.fn(),
                registerFileWithOwnership: vi.fn(async () => ({ ref: lockedRef, created: true })),
                withPendingOpen,
                remove: vi.fn(async () => undefined),
            },
            getBrowserDocumentFileName: () => 'locked.pdf',
        }));
        vi.doMock('@app/platform/browser-api/browserWorkingCopyService', () => ({
            openDocumentPaths: vi.fn(async () => ({ kind: 'pdf-needs-password', originalPath: lockedRef })),
        }));
        const { browserPlatformApi } = await import('@app/platform/browserPlatformApi');
        await expect(browserPlatformApi.documentPicker.openDocumentDialog()).resolves.toMatchObject({ kind: 'pdf-needs-password' });
        expect(withPendingOpen).toHaveBeenCalledWith([lockedRef], expect.any(Function), expect.any(Function));
        const keepOpen = withPendingOpen.mock.calls[0]?.[2];
        expect([keepOpen?.({ kind: 'pdf-needs-password' }), keepOpen?.({ kind: 'djvu' }), keepOpen?.({ kind: 'pdf' })]).toEqual([
            true,
            true,
            false,
        ]);
    });

    it('reports Scan Cleanup support without OffscreenCanvas or createImageBitmap', async () => {
        vi.stubGlobal('window', {});
        vi.stubGlobal('Worker', class {});
        vi.stubGlobal('WebAssembly', {});
        vi.stubGlobal('OffscreenCanvas', undefined);
        vi.stubGlobal('createImageBitmap', undefined);
        const [{ browserPlatformApi }, { browserScanCleanupCapability }] = await Promise.all([
            import('@app/platform/browserPlatformApi'),
            import('@app/platform/browser-api/browserScanCleanupCapability'),
        ]);
        const expected = { preview: true, detection: true, calibration: true, conversion: true };
        expect(browserPlatformApi.scanCleanup.getSupport()).toEqual(expected);
        expect(browserScanCleanupCapability.getSupport()).toEqual(expected);
    });
});
