import type * as TDdjvuConversionModule from '@electron/features/djvu/main/ddjvuConversion';
import type * as TEmbedBookmarksModule from '@electron/features/djvu/main/embedBookmarksIntoPdfFile';
import type * as TPdfExportModule from '@electron/features/djvu/main/pdfExport';
import type * as TViewingModule from '@electron/features/djvu/main/viewing';

import type { TRegisteredHandler } from '@tests/unit/electron/helpers/ipcRegistryHarness';
import { mkdirSync, mkdtempSync, readFileSync, rmSync, statSync, symlinkSync, writeFileSync } from 'fs';
import { tmpdir } from 'os';
import { join } from 'path';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { DJVU_PLATFORM_FEATURE } from '@contracts/djvuPlatformFeature';
import { PLATFORM_FEATURE_TRANSPORTS } from '@contracts/platformFeatureTransport';
import { requireJobId, requireRequestId } from '@contracts/shared';
import * as v from 'valibot';
import { registerPlatformFeatureHandlers } from '@electron/platform-ipc/validatedIpcRegistrar';
import { createDeferred, createTestEventSender } from '@tests/helpers/electronEventEmitterHarness';

const mocks = vi.hoisted(() => ({
    handlers: new Map<string, TRegisteredHandler>(),
    ipcHandle: vi.fn<(channel: string, handler: TRegisteredHandler) => void>(),
    estimateSizes: vi.fn(),
    getDjvuPageCount: vi.fn(),
    getDjvuResolution: vi.fn(),
    getDjvuOutlineBookmarks: vi.fn(),
    getDjvuPageComponentMap: vi.fn(),
    getDjvuHasText: vi.fn(),
    getDjvuMetadata: vi.fn(),
    handleDjvuConvertToPdf: vi.fn(),
    handleDjvuCancel: vi.fn(),
    handleDjvuOpenForViewing: vi.fn(),
    getDjvuOutputJobState: vi.fn(),
    subscribeDjvuProgress: vi.fn(),
    cancelConversion: vi.fn(),
    convertDjvuToPdfFile: vi.fn(),
    withDjvuNativeResourceLease: vi.fn(),
    buildCompactDjvuAwarePdfFromDjvu: vi.fn(),
    detectDjvuHasText: vi.fn(),
    isAllowedDjvuViewingPath: vi.fn(),
    getDjvuPageSizesForViewing: vi.fn(),
    getDjvuPageSourceInfoForViewing: vi.fn(),
    renderDjvuPagePreview: vi.fn(),
    releaseDjvuViewingPath: vi.fn(),
    cleanupDjvuTempPdfPath: vi.fn(),
    pruneStaleDjvuArtifactJobs: vi.fn(),
    getRecentFiles: vi.fn(),
    readDjvuPageText: vi.fn(),
    sendPlatformEvent: vi.fn(),
    senderSend: vi.fn(),
    printManagedTempPdfPath: vi.fn(),
    optimizeGeneratedPdfForInteraction: vi.fn(async () => undefined),
    hostResourceTier: 'high' as 'low' | 'medium' | 'high',
    embedBookmarksIntoPdfFile: null as
        | ((
              ...args: Parameters<typeof TEmbedBookmarksModule.embedBookmarksIntoPdfFile>
          ) => ReturnType<typeof TEmbedBookmarksModule.embedBookmarksIntoPdfFile>)
        | null,
}));

vi.mock('electron', () => ({
    app: {
        isPackaged: false,
        getPath: vi.fn(() => '/tmp'),
    },
    BrowserWindow: { fromWebContents: vi.fn(() => null) },
    ipcMain: {
        handle: (channel: string, handler: TRegisteredHandler) => {
            mocks.ipcHandle(channel, handler);
            mocks.handlers.set(channel, handler);
        },
    },
}));

vi.mock('@electron/features/djvu/main/estimateSizes', () => ({ estimateSizes: mocks.estimateSizes }));
vi.mock('@electron/features/djvu/main/metadata', () => ({
    getDjvuPageCount: mocks.getDjvuPageCount,
    getDjvuResolution: mocks.getDjvuResolution,
    getDjvuOutlineBookmarks: mocks.getDjvuOutlineBookmarks,
    getDjvuPageComponentMap: mocks.getDjvuPageComponentMap,
    getDjvuHasText: mocks.getDjvuHasText,
    getDjvuMetadata: mocks.getDjvuMetadata,
}));
vi.mock('@electron/features/djvu/main/pdfExport', () => ({
    handleDjvuConvertToPdf: mocks.handleDjvuConvertToPdf,
    handleDjvuCancel: mocks.handleDjvuCancel,
    getDjvuOutputJobState: mocks.getDjvuOutputJobState,
    subscribeDjvuProgress: mocks.subscribeDjvuProgress,
}));
vi.mock('@electron/features/djvu/main/viewing', async (importOriginal) => ({
    ...(await importOriginal<typeof TViewingModule>()),
    handleDjvuOpenForViewing: mocks.handleDjvuOpenForViewing,
    isAllowedDjvuViewingPath: mocks.isAllowedDjvuViewingPath,
    releaseDjvuViewingPath: mocks.releaseDjvuViewingPath,
    cleanupDjvuTempPdfPath: mocks.cleanupDjvuTempPdfPath,
}));
vi.mock('@electron/features/djvu/main/djvuArtifactManifest', () => ({ pruneStaleDjvuArtifactJobs: mocks.pruneStaleDjvuArtifactJobs }));
vi.mock('@electron/recentFiles', () => ({ getRecentFiles: mocks.getRecentFiles }));
vi.mock('@electron/features/djvu/main/pagePreview', () => ({
    DJVU_PAGE_SIZE_ARRAY_MAX_PAGES: 10_000,
    getDjvuPageSourceInfoForViewing: mocks.getDjvuPageSourceInfoForViewing,
    getDjvuPageSizesForViewing: mocks.getDjvuPageSizesForViewing,
    renderDjvuPagePreview: mocks.renderDjvuPagePreview,
}));
vi.mock('@electron/features/djvu/main/ddjvuConversion', () => ({
    cancelConversion: mocks.cancelConversion,
    convertDjvuToPdfFile: mocks.convertDjvuToPdfFile,
    withDjvuNativeResourceLease: mocks.withDjvuNativeResourceLease,
}));
vi.mock('@electron/features/djvu/main/buildCompactDjvuAwarePdfFromDjvu', () => ({
    buildCompactDjvuAwarePdfFromDjvu: mocks.buildCompactDjvuAwarePdfFromDjvu,
}));
vi.mock('@electron/features/djvu/main/textSearch', () => ({
    detectDjvuHasText: mocks.detectDjvuHasText,
    readDjvuPageText: mocks.readDjvuPageText,
}));
vi.mock('@electron/utils/sendPlatformEvent', () => ({ sendPlatformEvent: mocks.sendPlatformEvent }));
vi.mock('@electron/utils/printHandoff', () => ({
    PRINT_DJVU_TEMP_PREFIX: 'evb-djvu-print-',
    printManagedTempPdfPath: mocks.printManagedTempPdfPath,
}));
vi.mock('@electron/features/documents/public/pdfSaveAsOptimization', () => ({
    optimizeGeneratedPdfForInteraction: mocks.optimizeGeneratedPdfForInteraction,
}));
vi.mock('@electron/resources/hostResourceProfile', () => ({
    getHostResourceProfileSnapshot: () => ({
        logicalCpus: 8,
        totalRamBytes: 16 * 1024 * 1024 * 1024,
        safeMode: false,
        detectedTier: mocks.hostResourceTier,
        performanceMode: 'auto',
        tier: mocks.hostResourceTier,
    }),
}));
vi.mock('@electron/features/djvu/main/embedBookmarksIntoPdfFile', async (importOriginal) => {
    const actual = await importOriginal<typeof TEmbedBookmarksModule>();
    return {
        ...actual,
        embedBookmarksIntoPdfFile: (...args: Parameters<typeof TEmbedBookmarksModule.embedBookmarksIntoPdfFile>) =>
            (mocks.embedBookmarksIntoPdfFile ?? actual.embedBookmarksIntoPdfFile)(...args),
    };
});

vi.mock('@electron/utils/createLogger', () => ({
    createLogger: () => ({
        debug: vi.fn(),
        info: vi.fn(),
        warn: vi.fn(),
        error: vi.fn(),
    }),
}));
const { default: prepareDjvuMainBindings } = await import('@electron/features/djvu/mainBindings');
const { configureMainJobBroker, mainJobBroker } = await import('@electron/resources/jobBroker');

function registerDjvuIpcAdapter() {
    registerPlatformFeatureHandlers(
        {
            handle: (channel: string, handler: TRegisteredHandler) => {
                mocks.ipcHandle(channel, handler);
                mocks.handlers.set(channel, handler);
            },
        } as never,
        DJVU_PLATFORM_FEATURE,
        prepareDjvuMainBindings(),
    );
}

configureMainJobBroker({
    logicalCpus: 8,
    totalRamBytes: 16 * 1024 * 1024 * 1024,
    safeMode: false,
    detectedTier: 'high',
    performanceMode: 'auto',
    tier: 'high',
});

function createIpcEvent(senderId: number) {
    return { sender: createTestEventSender(senderId, mocks.senderSend) };
}

function getHandler(channel: string) {
    const handler = mocks.handlers.get(channel);
    if (!handler) {
        throw new Error(`IPC handler is not registered for channel "${channel}"`);
    }
    return handler;
}

interface IPreviewResult {
    bytes: Uint8Array;
    width: number;
    height: number;
}

function createPendingPreviews(count: number) {
    const previews = Array.from({ length: count }, () => createDeferred<IPreviewResult>());
    previews.forEach((preview) => mocks.renderDjvuPagePreview.mockReturnValueOnce(preview.promise));
    return previews;
}

function resolvePreview(preview: ReturnType<typeof createDeferred<IPreviewResult>>, byte: number) {
    preview.resolve({
        bytes: new Uint8Array([byte]),
        width: 100,
        height: 200,
    });
}

describe('registerDjvuIpcAdapter', () => {
    beforeEach(() => {
        mocks.handlers.clear();
        vi.clearAllMocks();
        mocks.hostResourceTier = 'high';
        mocks.embedBookmarksIntoPdfFile = null;

        mocks.getDjvuPageCount.mockResolvedValue(1);
        mocks.getDjvuResolution.mockResolvedValue(300);
        mocks.getDjvuOutlineBookmarks.mockResolvedValue([]);
        mocks.getDjvuPageComponentMap.mockResolvedValue(new Map());
        mocks.getDjvuHasText.mockResolvedValue(true);
        mocks.getDjvuMetadata.mockResolvedValue({});
        mocks.readDjvuPageText.mockResolvedValue('');
        mocks.estimateSizes.mockReturnValue([]);
        mocks.handleDjvuConvertToPdf.mockResolvedValue({ success: true });
        mocks.handleDjvuCancel.mockResolvedValue({ canceled: true });
        mocks.handleDjvuOpenForViewing.mockResolvedValue({ success: true });
        mocks.cancelConversion.mockResolvedValue(true);
        mocks.convertDjvuToPdfFile.mockReset();
        mocks.withDjvuNativeResourceLease.mockImplementation(async (options: { task: () => Promise<unknown> }) => options.task());
        mocks.isAllowedDjvuViewingPath.mockReturnValue(true);
        mocks.getDjvuPageSizesForViewing.mockResolvedValue([
            {
                width: 100,
                height: 200,
                dpi: 300,
            },
        ]);
        mocks.getDjvuPageSourceInfoForViewing.mockResolvedValue({
            pageCount: 1,
            pageNumber: 1,
            pageSize: {
                width: 100,
                height: 200,
                dpi: 300,
            },
            sourceSize: 1,
            sourceModifiedAt: 1,
        });
        mocks.renderDjvuPagePreview.mockResolvedValue({
            bytes: new Uint8Array([1]),
            width: 100,
            height: 200,
        });
        mocks.releaseDjvuViewingPath.mockReturnValue(undefined);
        mocks.cleanupDjvuTempPdfPath.mockResolvedValue(undefined);
        mocks.pruneStaleDjvuArtifactJobs.mockResolvedValue(0);
        mocks.getRecentFiles.mockResolvedValue([]);
    });

    it('prunes only manifest-owned stale artifact jobs during registration', () => {
        registerDjvuIpcAdapter();

        expect(mocks.pruneStaleDjvuArtifactJobs).toHaveBeenCalledOnce();
    });

    it('releases symlinked viewing paths using the opened spelling while the source still exists', async () => {
        const tempRoot = mkdtempSync(join(tmpdir(), 'evb-djvu-release-test-'));
        try {
            const realPath = join(tempRoot, 'real.djvu');
            const symlinkPath = join(tempRoot, 'link.djvu');
            writeFileSync(realPath, new Uint8Array([1]));
            symlinkSync(realPath, symlinkPath);

            const { allowOpenPath } = await import('@electron/file-access/openPathCapabilities');
            const event = createIpcEvent(1);
            allowOpenPath(symlinkPath, event.sender as never);
            registerDjvuIpcAdapter();
            const handler = getHandler('djvu:releaseViewingPath');

            handler(event, symlinkPath);

            expect(mocks.releaseDjvuViewingPath).toHaveBeenCalledWith(
                expect.objectContaining({
                    sender: event.sender,
                    senderId: 1,
                }),
                symlinkPath,
            );
        } finally {
            rmSync(tempRoot, {
                force: true,
                recursive: true,
            });
        }
    });

    it('requires an active viewing grant before probing page sizes', async () => {
        const tempRoot = mkdtempSync(join(tmpdir(), 'evb-djvu-size-test-'));
        try {
            const realPath = join(tempRoot, 'real.djvu');
            writeFileSync(realPath, new Uint8Array([1]));

            const { allowOpenPath } = await import('@electron/file-access/openPathCapabilities');
            const event = createIpcEvent(1);
            allowOpenPath(realPath, event.sender as never);
            mocks.isAllowedDjvuViewingPath.mockReturnValue(false);
            registerDjvuIpcAdapter();
            const handler = getHandler('djvu:getPageSizes');

            await expect(handler(event, realPath)).rejects.toThrow('DjVu viewing path is not active');

            expect(mocks.getDjvuPageSizesForViewing).not.toHaveBeenCalled();
        } finally {
            rmSync(tempRoot, {
                force: true,
                recursive: true,
            });
        }
    });

    it('returns native page text and maps a nested outline to interactive provider shape', async () => {
        const tempRoot = mkdtempSync(join(tmpdir(), 'evb-djvu-provider-test-'));
        try {
            const realPath = join(tempRoot, 'real.djvu');
            writeFileSync(realPath, new Uint8Array([1]));
            const { allowOpenPath } = await import('@electron/file-access/openPathCapabilities');
            const event = createIpcEvent(1);
            allowOpenPath(realPath, event.sender as never);
            mocks.readDjvuPageText.mockResolvedValue('Native page text');
            mocks.getDjvuOutlineBookmarks.mockResolvedValue([
                {
                    title: 'Chapter',
                    pageIndex: 0,
                    namedDest: null,
                    bold: false,
                    italic: false,
                    color: null,
                    items: [
                        {
                            title: 'Section',
                            pageIndex: 2,
                            namedDest: null,
                            bold: false,
                            italic: false,
                            color: null,
                            items: [],
                        },
                    ],
                },
            ]);
            registerDjvuIpcAdapter();

            await expect(getHandler('djvu:getPageText')(event, realPath, 3)).resolves.toBe('Native page text');
            await expect(getHandler('djvu:getOutline')(event, realPath)).resolves.toEqual([
                {
                    title: 'Chapter',
                    pageNumber: 1,
                    children: [
                        {
                            title: 'Section',
                            pageNumber: 3,
                            children: [],
                        },
                    ],
                },
            ]);
        } finally {
            rmSync(tempRoot, {
                force: true,
                recursive: true,
            });
        }
    });

    it('allows read-only opening geometry prewarm for a persisted Recent DjVu without granting file access', async () => {
        const tempRoot = mkdtempSync(join(tmpdir(), 'evb-djvu-recent-source-info-test-'));
        try {
            const realPath = join(tempRoot, 'recent.djvu');
            writeFileSync(realPath, new Uint8Array([1]));
            mocks.getRecentFiles.mockResolvedValue([
                {
                    originalPath: realPath,
                    fileName: 'recent.djvu',
                    timestamp: 1,
                },
            ]);
            registerDjvuIpcAdapter();

            await expect(getHandler('djvu:getPageSourceInfo')(createIpcEvent(1), realPath, 1)).resolves.toMatchObject({
                pageCount: 1,
                pageNumber: 1,
            });

            expect(mocks.getDjvuPageSourceInfoForViewing).toHaveBeenCalledWith(realPath, 1, {
                memoryAdmissionTimeoutMs: 20_000,
            });
            expect(mocks.isAllowedDjvuViewingPath).not.toHaveBeenCalled();
        } finally {
            rmSync(tempRoot, {
                force: true,
                recursive: true,
            });
        }
    });

    it('prewarms only the exact persisted Recent filename without granting access', async () => {
        const directory = mkdtempSync(join(tmpdir(), 'evb-djvu-recent-identity-'));
        const sibling = join(directory, 'edge.djvu');
        const requested = `${sibling}\u00a0`;
        writeFileSync(sibling, 'one page');
        writeFileSync(requested, 'two pages');
        const { requireOpenPath } = await import('@electron/file-access/openPathCapabilities');
        const event = createIpcEvent(101);
        registerDjvuIpcAdapter();
        mocks.getDjvuPageSourceInfoForViewing.mockImplementation(async (path: string) => ({
            pageCount: readFileSync(path, 'utf8') === 'two pages' ? 2 : 1,
            pageNumber: 1,
            pageSize: {
                width: 100,
                height: 200,
                dpi: 300,
            },
            sourceSize: statSync(path).size,
            sourceModifiedAt: Math.trunc(statSync(path).mtimeMs),
        }));
        try {
            mocks.getRecentFiles.mockResolvedValue([
                {
                    originalPath: sibling,
                    fileName: 'edge.djvu',
                    timestamp: 1,
                },
            ]);
            await expect(getHandler('djvu:getPageSourceInfo')(event, requested, 1)).rejects.toThrow('Path not allowed');
            mocks.getRecentFiles.mockResolvedValue([
                {
                    originalPath: requested,
                    fileName: 'edge.djvu\u00a0',
                    timestamp: 1,
                },
            ]);
            await expect(getHandler('djvu:getPageSourceInfo')(event, requested, 1)).resolves.toMatchObject({ pageCount: 2 });
            expect(() => requireOpenPath(requested, event.sender as never)).toThrow('Path not allowed');
        } finally {
            mocks.getDjvuPageSourceInfoForViewing.mockReset();
            rmSync(directory, {
                recursive: true,
                force: true,
            });
        }
    });

    it('reads the exact bytes and size of a DjVu filename with trailing no-break space', async () => {
        const directory = mkdtempSync(join(tmpdir(), 'evb-djvu-read-identity-'));
        const sibling = join(directory, 'edge.djvu');
        const requested = `${sibling}\u00a0`;
        const { allowOpenPathsForOwnerId } = await import('@electron/file-access/openPathCapabilities');
        const { handleFileRead, handleFileStat } = await import('@electron/features/documents/main/documentFileReadHandlers');
        try {
            writeFileSync(sibling, 'one page');
            writeFileSync(requested, 'two pages from the exact file');
            allowOpenPathsForOwnerId([sibling, requested], 103);
            await expect(handleFileStat({ senderId: 103 }, requested)).resolves.toMatchObject({ size: 29 });
            expect(Buffer.from(await handleFileRead({ senderId: 103 }, requested)).toString()).toBe('two pages from the exact file');
            expect(Buffer.from(await handleFileRead({ senderId: 103 }, sibling)).toString()).toBe('one page');
        } finally {
            rmSync(directory, {
                recursive: true,
                force: true,
            });
        }
    });

    it('releases the exact viewing lease while retaining its sibling, including after removal', async () => {
        const directory = mkdtempSync(join(tmpdir(), 'evb-djvu-release-identity-'));
        const sibling = join(directory, 'edge.djvu');
        const requested = `${sibling}\u00a0`;
        const viewing = await vi.importActual<typeof TViewingModule>('@electron/features/djvu/main/viewing');
        const { allowOpenPaths } = await import('@electron/file-access/openPathCapabilities');
        const event = createIpcEvent(102);
        const context = {
            ...event,
            senderId: 102,
        };
        registerDjvuIpcAdapter();
        mocks.releaseDjvuViewingPath.mockImplementation(viewing.releaseDjvuViewingPath);
        try {
            writeFileSync(sibling, 'one page');
            writeFileSync(requested, 'two pages');
            allowOpenPaths([sibling, requested], event.sender as never);
            for (const removed of [false, true]) {
                viewing.adoptDjvuViewingPath(context as never, sibling, null);
                viewing.adoptDjvuViewingPath(context as never, requested, null);
                if (removed) {
                    rmSync(requested);
                }
                await getHandler('djvu:releaseViewingPath')(event, requested);
                expect(viewing.isAllowedDjvuViewingPath(requested, 102)).toBe(false);
                expect(viewing.isAllowedDjvuViewingPath(sibling, 102)).toBe(true);
                viewing.releaseDjvuViewingPath(context as never, sibling);
            }
        } finally {
            viewing.releaseDjvuViewingPath(context as never, requested);
            viewing.releaseDjvuViewingPath(context as never, sibling);
            mocks.releaseDjvuViewingPath.mockReset();
            rmSync(directory, {
                recursive: true,
                force: true,
            });
        }
    });

    it('rejects opening geometry prewarm for an ungranted DjVu outside the persisted Recent list', async () => {
        const tempRoot = mkdtempSync(join(tmpdir(), 'evb-djvu-untrusted-source-info-test-'));
        try {
            const realPath = join(tempRoot, 'untrusted.djvu');
            writeFileSync(realPath, new Uint8Array([1]));
            registerDjvuIpcAdapter();

            await expect(getHandler('djvu:getPageSourceInfo')(createIpcEvent(1), realPath, 1)).rejects.toThrow('Path not allowed');

            expect(mocks.getDjvuPageSourceInfoForViewing).not.toHaveBeenCalled();
        } finally {
            rmSync(tempRoot, {
                force: true,
                recursive: true,
            });
        }
    });

    it('renders a page preview only for an active viewing path', async () => {
        const tempRoot = mkdtempSync(join(tmpdir(), 'evb-djvu-preview-test-'));
        try {
            const realPath = join(tempRoot, 'real.djvu');
            writeFileSync(realPath, new Uint8Array([1]));

            const { allowOpenPath } = await import('@electron/file-access/openPathCapabilities');
            const event = createIpcEvent(1);
            allowOpenPath(realPath, event.sender as never);
            registerDjvuIpcAdapter();
            const handler = getHandler('djvu:renderPagePreview');

            await expect(handler(event, realPath, 1, { subsample: 3 })).resolves.toEqual({
                bytes: new Uint8Array([1]),
                width: 100,
                height: 200,
            });

            expect(mocks.renderDjvuPagePreview).toHaveBeenCalledWith(
                realPath,
                1,
                expect.objectContaining({
                    previewRequestId: expect.stringMatching(/^djvu-preview-/u),
                    subsample: 3,
                }),
                expect.objectContaining({
                    cancelGroup: expect.stringMatching(/^djvu-preview:1:djvu-preview-/u),
                    signal: expect.any(AbortSignal),
                }),
            );
            expect(mocks.getDjvuPageCount).not.toHaveBeenCalled();
        } finally {
            rmSync(tempRoot, {
                force: true,
                recursive: true,
            });
        }
    });

    it('isolates identical preview request ids and cancellation across senders', async () => {
        const tempRoot = mkdtempSync(join(tmpdir(), 'evb-djvu-preview-sender-key-test-'));
        try {
            const realPath = join(tempRoot, 'real.djvu');
            writeFileSync(realPath, new Uint8Array([1]));
            const [firstPreview, secondPreview] = createPendingPreviews(2);

            const { allowOpenPath } = await import('@electron/file-access/openPathCapabilities');
            const firstEvent = createIpcEvent(21);
            const secondEvent = createIpcEvent(22);
            allowOpenPath(realPath, firstEvent.sender as never);
            allowOpenPath(realPath, secondEvent.sender as never);
            registerDjvuIpcAdapter();
            const renderHandler = getHandler('djvu:renderPagePreview');
            const cancelHandler = getHandler('djvu:cancelPagePreview');

            const firstRun = renderHandler(firstEvent, realPath, 1, {
                previewRequestId: 'shared-preview-id',
                subsample: 3,
            });
            const secondRun = renderHandler(secondEvent, realPath, 1, {
                previewRequestId: 'shared-preview-id',
                subsample: 3,
            });

            await vi.waitFor(() => expect(mocks.renderDjvuPagePreview).toHaveBeenCalledTimes(2));
            const firstOperation = mocks.renderDjvuPagePreview.mock.calls[0]?.[3];
            const secondOperation = mocks.renderDjvuPagePreview.mock.calls[1]?.[3];
            expect(firstOperation).toMatchObject({
                cancelGroup: 'djvu-preview:21:shared-preview-id',
                signal: expect.any(AbortSignal),
            });
            expect(secondOperation).toMatchObject({
                cancelGroup: 'djvu-preview:22:shared-preview-id',
                signal: expect.any(AbortSignal),
            });

            await expect(cancelHandler(firstEvent, 'shared-preview-id')).resolves.toEqual({ canceled: true });

            expect(firstOperation?.signal.aborted).toBe(true);
            expect(secondOperation?.signal.aborted).toBe(false);
            expect(mocks.cancelConversion).toHaveBeenCalledWith('djvu-preview:21:shared-preview-id');
            expect(mocks.cancelConversion).not.toHaveBeenCalledWith('djvu-preview:22:shared-preview-id');

            resolvePreview(firstPreview!, 1);
            resolvePreview(secondPreview!, 2);
            await expect(firstRun).resolves.toMatchObject({ width: 100 });
            await expect(secondRun).resolves.toMatchObject({ width: 100 });
        } finally {
            rmSync(tempRoot, {
                force: true,
                recursive: true,
            });
        }
    });

    it('rejects oversized preview request ids at the boundary before starting native work', () => {
        const codec = DJVU_PLATFORM_FEATURE.ipcCodecs[DJVU_PLATFORM_FEATURE.invokeChannels.renderPagePreview]!;
        expect(() => codec.decodeArgs(['/tmp/book.djvu', 1, { previewRequestId: 'x'.repeat(129) }])).toThrow(
            'renderPagePreview.options.previewRequestId exceeds maximum length (128)',
        );
        expect(mocks.renderDjvuPagePreview).not.toHaveBeenCalled();
    });

    it('cancels a sender first queued preview on main-frame navigation before broker admission', async () => {
        const tempRoot = mkdtempSync(join(tmpdir(), 'evb-djvu-preview-nav-queued-test-'));
        const capacity = mainJobBroker.getSnapshot().capacity;
        const blocker = await mainJobBroker.acquire({
            ownerId: 'busy-heavy-job',
            kind: 'heavy-work',
            priority: 'user',
            memoryAdmissionTimeoutMs: null,
            resources: capacity,
        });
        try {
            const realPath = join(tempRoot, 'real.djvu');
            writeFileSync(realPath, new Uint8Array([1]));
            const { allowOpenPath } = await import('@electron/file-access/openPathCapabilities');
            const event = createIpcEvent(55);
            allowOpenPath(realPath, event.sender as never);
            registerDjvuIpcAdapter();
            const handler = getHandler('djvu:renderPagePreview');

            const queuedPreview = handler(event, realPath, 1, {
                previewRequestId: 'first-queued-preview',
                subsample: 3,
            });
            const queuedRejection = expect(queuedPreview).rejects.toThrow('Renderer navigation canceled DjVu preview operations');
            await vi.waitFor(() => expect(mainJobBroker.getSnapshot().queued).toBe(1));

            event.sender.emit('did-start-navigation', {}, 'https://example.test/next', false, true);
            await queuedRejection;

            expect(blocker.release()).toBe(true);
            await Promise.resolve();
            await Promise.resolve();
            expect(mocks.renderDjvuPagePreview).not.toHaveBeenCalled();
            expect(mainJobBroker.getSnapshot()).toMatchObject({
                active: 0,
                queued: 0,
            });
        } finally {
            blocker.release();
            rmSync(tempRoot, {
                force: true,
                recursive: true,
            });
        }
    });
});

describe('native DjVu open admission', async () => {
    const { getAdmittedDjvuViewingSource, handleDjvuOpenForViewing, releaseDjvuViewingPath } = await vi.importActual<typeof TViewingModule>(
        '@electron/features/djvu/main/viewing',
    );
    const { NativeProcessError } = await import('@electron/native-tools/processResult');
    const DJVU_FIXTURE_SOURCES = join(process.cwd(), 'tests/fixtures/djvu/sources');
    const nativeRejection = 'djvused failed with exit code 10. Unrecognized DjVu Message: DjVuDocEditor.open_fail';

    async function openWithProbeFailure(
        pageCountFailure: unknown,
        source: Buffer | string = readFileSync(join(DJVU_FIXTURE_SOURCES, 'layered.djvu')),
        options: { unreadableAfterProbe?: boolean } = {},
    ) {
        const directory = mkdtempSync(join(tmpdir(), 'djvu-open-admission-'));
        const djvuPath = join(directory, 'book.djvu');
        writeFileSync(djvuPath, source);
        mocks.getDjvuPageSourceInfoForViewing.mockReset().mockRejectedValueOnce(pageCountFailure);
        mocks.getDjvuPageCount.mockReset().mockImplementationOnce(() => {
            // A directory has no bytes to read on any platform or as any user.
            if (options.unreadableAfterProbe) {
                rmSync(djvuPath);
                mkdirSync(djvuPath);
            }
            return Promise.reject(pageCountFailure);
        });
        try {
            return await handleDjvuOpenForViewing(createIpcEvent(91) as never, djvuPath as never, undefined, false);
        } finally {
            rmSync(directory, {
                force: true,
                recursive: true,
            });
        }
    }

    beforeEach(() => {
        vi.clearAllMocks();
        mocks.getDjvuPageSourceInfoForViewing.mockReset();
        mocks.getDjvuPageCount.mockReset();
    });

    it.each([
        ['HTML', '<html><head><title>Сайт временно недоступен</title></head></html>', 'html'],
        ['PDF', '%PDF-1.7\n%%EOF\n', 'pdf'],
    ])('refuses %s bytes named .djvu before invoking a native probe', async (_label, bytes, detectedFormat) => {
        const result = await openWithProbeFailure(new Error('Native probe must not run'), bytes);
        expect(result).toMatchObject({
            success: false,
            errorEnvelope: {
                code: 'not-djvu',
                detectedFormat,
            },
        });
        expect(result.error).not.toContain('Native probe must not run');
        expect(mocks.getDjvuPageSourceInfoForViewing).not.toHaveBeenCalled();
        expect(mocks.getDjvuPageCount).not.toHaveBeenCalled();
    });

    it('classifies a djvused refusal of a truncated DjVu as invalid and keeps the native message as diagnostics', async () => {
        const truncated = readFileSync(join(DJVU_FIXTURE_SOURCES, 'corrupt-truncated.djvu'));
        for (const bytes of [truncated, truncated.subarray(4), Buffer.from('AT&TFORM')]) {
            await expect(openWithProbeFailure(new NativeProcessError('exit-code', 10, null, nativeRejection), bytes)).resolves.toEqual({
                success: false,
                error: nativeRejection,
                errorEnvelope: {
                    code: 'invalid-djvu',
                    message: nativeRejection,
                },
            });
            expect(mocks.getDjvuPageCount).toHaveBeenCalledOnce();
        }
    });

    it('does not call a killed, failed or unavailable native tool an invalid DjVu', async () => {
        for (const failure of [
            new NativeProcessError('signal', null, 'SIGKILL', 'djvused failed after signal SIGKILL'),
            new NativeProcessError('exit-code', 1, null, 'djvused failed with exit code 1'),
            Object.assign(new Error('spawn djvused ENOENT'), { code: 'EACCES' }),
        ]) {
            const result = await openWithProbeFailure(failure);
            expect(result).toEqual({
                success: false,
                error: failure.message,
            });
        }
    });

    it('carries the page-count fallback source through a durable open completion into the sender grant', async () => {
        const { startDurableDjvuOpenJob } = await vi.importActual<typeof TPdfExportModule>('@electron/features/djvu/main/pdfExport');
        const directory = mkdtempSync(join(tmpdir(), 'djvu-open-durable-'));
        const djvuPath = join(directory, 'book.djvu');
        writeFileSync(djvuPath, readFileSync(join(DJVU_FIXTURE_SOURCES, 'layered.djvu')));
        const openDurably = async (senderId: number, requestId: string) => {
            const context = {
                ...createIpcEvent(senderId),
                senderId,
            };
            mocks.sendPlatformEvent.mockClear();
            startDurableDjvuOpenJob(
                context as never,
                requireJobId(`djvu-open-${senderId}-${requestId}`),
                djvuPath as never,
                requireRequestId(requestId),
                (signal) => handleDjvuOpenForViewing(context as never, djvuPath as never, signal, false),
            );
            const completion = await vi.waitFor(() => {
                const sent = mocks.sendPlatformEvent.mock.calls.find(
                    ([, channel]) => channel === DJVU_PLATFORM_FEATURE.eventChannels.onOpenComplete,
                );
                expect(sent).toBeDefined();
                return sent![2];
            });
            return v.parse(DJVU_PLATFORM_FEATURE.events.onOpenComplete.payload, completion);
        };
        try {
            mocks.getDjvuPageSourceInfoForViewing.mockRejectedValueOnce(new Error('page size probe failed'));
            mocks.getDjvuPageCount.mockResolvedValueOnce(12);
            const source = {
                sourceSize: readFileSync(join(DJVU_FIXTURE_SOURCES, 'layered.djvu')).length,
                sourceModifiedAt: Math.trunc(statSync(djvuPath).mtimeMs),
            };
            await expect(openDurably(97, 'durable-unchanged')).resolves.toMatchObject({
                success: true,
                pageCount: 12,
                source,
            });
            await expect(getAdmittedDjvuViewingSource(djvuPath, 97)).resolves.toEqual({
                originalPath: djvuPath,
                ...source,
            });

            mocks.getDjvuPageSourceInfoForViewing.mockRejectedValueOnce(new Error('page size probe failed'));
            mocks.getDjvuPageCount.mockImplementationOnce(() => {
                writeFileSync(djvuPath, 'AT&TFORM replaced while counting');
                return Promise.resolve(12);
            });
            const changed = await openDurably(98, 'durable-changed');
            expect(changed).toMatchObject({ success: true });
            expect(changed).not.toHaveProperty('source');
            await expect(getAdmittedDjvuViewingSource(djvuPath, 98)).resolves.toBeNull();
        } finally {
            rmSync(directory, {
                force: true,
                recursive: true,
            });
        }
    });

    it('admits the page-count fallback as the source it counted only when the source did not change during the count', async () => {
        const directory = mkdtempSync(join(tmpdir(), 'djvu-open-admission-'));
        const djvuPath = join(directory, 'book.djvu');
        const context = {
            ...createIpcEvent(95),
            senderId: 95,
        };
        writeFileSync(djvuPath, readFileSync(join(DJVU_FIXTURE_SOURCES, 'layered.djvu')));
        try {
            mocks.getDjvuPageSourceInfoForViewing.mockRejectedValueOnce(new Error('page size probe failed'));
            mocks.getDjvuPageCount.mockResolvedValueOnce(12);
            await expect(handleDjvuOpenForViewing(context as never, djvuPath as never)).resolves.toMatchObject({ success: true });
            await expect(getAdmittedDjvuViewingSource(djvuPath, 95)).resolves.toMatchObject({
                originalPath: djvuPath,
                sourceSize: readFileSync(join(DJVU_FIXTURE_SOURCES, 'layered.djvu')).length,
            });
            await expect(getAdmittedDjvuViewingSource(djvuPath, 96)).resolves.toBeNull();
            releaseDjvuViewingPath(context as never, djvuPath);

            mocks.getDjvuPageSourceInfoForViewing.mockRejectedValueOnce(new Error('page size probe failed'));
            mocks.getDjvuPageCount.mockImplementationOnce(() => {
                writeFileSync(djvuPath, 'AT&TFORM replaced while counting');
                return Promise.resolve(12);
            });
            const changed = await handleDjvuOpenForViewing(context as never, djvuPath as never);
            expect(changed).toMatchObject({ success: true });
            expect(changed).not.toHaveProperty('source');
            await expect(getAdmittedDjvuViewingSource(djvuPath, 95)).resolves.toBeNull();
            releaseDjvuViewingPath(context as never, djvuPath);
        } finally {
            rmSync(directory, {
                force: true,
                recursive: true,
            });
        }
    });

    it.each([
        ['direct', 'text'],
        ['compact-djvu-aware', 'text'],
        ['direct', 'no text'],
        ['compact-djvu-aware', 'no text'],
        ['direct', 'unreadable text'],
        ['compact-djvu-aware', 'unreadable text'],
    ] as const)('reports omitted source text on a %s export unless the scan proves no text (%s)', async (pdfStrategy, source) => {
        const { handleDjvuConvertToPdf } = await vi.importActual<typeof TPdfExportModule>('@electron/features/djvu/main/pdfExport');
        const { withDjvuNativeResourceLease } = await vi.importActual<typeof TDdjvuConversionModule>(
            '@electron/features/djvu/main/ddjvuConversion',
        );
        const { allowDjvuWritePath } = await import('@electron/features/djvu/main/exportPaths');
        const { PDFDocument } = await import('pdf-lib');
        const pdf = await PDFDocument.create();
        pdf.addPage([100, 200]);
        const pdfBytes = await pdf.save();
        const directory = mkdtempSync(join(tmpdir(), 'djvu-source-text-notice-'));
        const djvuPath = join(directory, 'book.djvu');
        const outputPath = join(directory, 'book.pdf');
        writeFileSync(djvuPath, readFileSync(join(DJVU_FIXTURE_SOURCES, 'layered.djvu')));
        const senderId = 109;
        const event = createIpcEvent(senderId);
        allowDjvuWritePath(outputPath, senderId);
        const writeOutput = async (targetOutputPath: string) => {
            writeFileSync(targetOutputPath, pdfBytes);
            return {
                success: true,
                outputPath: targetOutputPath,
                fileSize: pdfBytes.byteLength,
            };
        };

        mocks.withDjvuNativeResourceLease.mockImplementation(withDjvuNativeResourceLease);
        mocks.getDjvuPageCount.mockResolvedValueOnce(1);
        mocks.getDjvuResolution.mockResolvedValueOnce(300);
        mocks.getDjvuPageSizesForViewing.mockResolvedValueOnce([
            {
                width: 100,
                height: 200,
                dpi: 300,
            },
        ]);
        mocks.convertDjvuToPdfFile.mockImplementationOnce(async (_input: string, targetOutputPath: string) =>
            writeOutput(targetOutputPath),
        );
        mocks.buildCompactDjvuAwarePdfFromDjvu.mockImplementationOnce(async (options: { outputPath: string }) =>
            writeOutput(options.outputPath),
        );
        if (source === 'unreadable text') {
            mocks.detectDjvuHasText.mockRejectedValueOnce(new Error('corrupt_text: DjVu text layer could not be decoded'));
        } else {
            mocks.detectDjvuHasText.mockResolvedValueOnce(source === 'text');
        }

        try {
            const result = await handleDjvuConvertToPdf(
                {
                    ...event,
                    senderId,
                } as never,
                djvuPath as never,
                outputPath,
                {
                    jobId: requireJobId(`djvu-source-text-notice-${pdfStrategy}-${source.replaceAll(' ', '-')}`),
                    pdfStrategy,
                    preserveBookmarks: false,
                },
            );

            expect(result).toMatchObject({ success: true });
            expect(mocks.detectDjvuHasText).toHaveBeenCalledOnce();
            if (source === 'no text') {
                expect(result).not.toHaveProperty('notice');
            } else {
                expect(result).toMatchObject({ notice: 'source-text-not-preserved' });
            }
        } finally {
            rmSync(directory, {
                force: true,
                recursive: true,
            });
        }
    });

    it('emits pdf:print:native-dialog-opened with the DjVu print requestId when the native print dialog opens', async () => {
        const { handleDjvuPrintPath } = await vi.importActual<typeof TPdfExportModule>('@electron/features/djvu/main/pdfExport');
        const { withDjvuNativeResourceLease } = await vi.importActual<typeof TDdjvuConversionModule>(
            '@electron/features/djvu/main/ddjvuConversion',
        );
        const { PDFDocument } = await import('pdf-lib');
        const pdf = await PDFDocument.create();
        pdf.addPage([100, 100]);
        const pdfBytes = await pdf.save();
        const directory = mkdtempSync(join(tmpdir(), 'evb-djvu-print-dialog-event-'));
        const djvuPath = join(directory, 'source.djvu');
        writeFileSync(djvuPath, readFileSync(join(DJVU_FIXTURE_SOURCES, 'layered.djvu')));
        const senderId = 110;
        const event = createIpcEvent(senderId);
        const requestId = requireRequestId('djvu-print-current-page-1');

        mocks.withDjvuNativeResourceLease.mockImplementation(withDjvuNativeResourceLease);
        mocks.getDjvuPageCount.mockResolvedValueOnce(2);
        mocks.getDjvuResolution.mockResolvedValueOnce(300);
        mocks.buildCompactDjvuAwarePdfFromDjvu.mockImplementationOnce(async (options: { outputPath: string }) => {
            writeFileSync(options.outputPath, pdfBytes);
            return { success: true, outputPath: options.outputPath, fileSize: pdfBytes.byteLength };
        });
        mocks.printManagedTempPdfPath.mockImplementationOnce(
            async (_context: unknown, _pdfPath: string, _title: string, handoffOptions?: { onNativeDialogOpened?: () => void }) => {
                handoffOptions?.onNativeDialogOpened?.();
                return { success: true };
            },
        );

        try {
            const result = await handleDjvuPrintPath(
                {
                    ...event,
                    senderId,
                } as never,
                djvuPath as never,
                {
                    pageNumbers: [1 as never],
                    viewMode: 'single',
                    orientation: 'auto',
                    requestId,
                    pdfStrategy: 'compact-djvu-aware',
                },
            );

            expect(result).toMatchObject({ success: true });
            expect(mocks.senderSend).toHaveBeenCalledWith(PLATFORM_FEATURE_TRANSPORTS.documentPdf.members.onNativePrintDialogOpened.event, {
                requestId,
            });
        } finally {
            rmSync(directory, {
                force: true,
                recursive: true,
            });
        }
    });
});
