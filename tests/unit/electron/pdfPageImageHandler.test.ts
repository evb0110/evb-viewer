import { EventEmitter } from 'node:events';
import { mkdtemp, rm, stat, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { TDocumentRevisionToken } from '@contracts/documentRevision';
import type { TPdfPageImageRequest } from '@contracts/pdfPageImage';
import {
    commitDocumentMutation,
    getWorkingCopyRevision,
    openDocumentFromFile,
    setDocumentStoreRootForTests,
} from '@electron/file-access/documentStore';
import { handlePdfPageImage } from '@electron/features/documents/main/nativePdfMetadata';
import { isAbortError } from '@electron/utils/abort';
import type * as TAppTempDir from '@electron/utils/appTempDir';

const mocks = vi.hoisted(() => ({
    appTempDir: '',
    resolveExistingReadablePdfPath: vi.fn(),
    resolveOriginalBackedReadTransport: vi.fn(),
    actualReadTransport: null as unknown as (...args: unknown[]) => unknown,
    runDesktopEngine: vi.fn(),
}));

vi.mock('electron', () => ({
    app: { getPath: () => mocks.appTempDir },
    webContents: { fromId: () => undefined },
}));

vi.mock('@electron/utils/appTempDir', async (importOriginal) => ({
    ...(await importOriginal<typeof TAppTempDir>()),
    getAppTempDir: () => mocks.appTempDir,
}));

vi.mock('@electron/features/documents/main/documentFilePathResolution', () => ({
    resolveExistingReadablePdfPath: mocks.resolveExistingReadablePdfPath,
}));

vi.mock('@electron/features/documents/main/documentFileReadHandlers', async (importOriginal) => {
    const actual = await importOriginal<Record<string, (...args: unknown[]) => unknown>>();
    mocks.actualReadTransport = actual.resolveDocumentReadTransport!;
    return { ...actual, resolveDocumentReadTransport: (...args: unknown[]) => mocks.resolveOriginalBackedReadTransport(...args) };
});

vi.mock('@electron/engine', () => ({
    runDesktopEngine: mocks.runDesktopEngine,
}));

const SAMPLE_REQUEST: TPdfPageImageRequest = {
    pageNumber: 2,
    resource: 'Im0',
    width: 2,
    height: 2,
};

const SAMPLE_PIXELS = new Uint8Array([255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 255, 255, 255, 128]);
const SAMPLE_DECODED_REPORT = {
    status: 'decoded',
    format: 'rgba8',
    width: 2,
    height: 2,
    byteLength: SAMPLE_PIXELS.byteLength,
    isMask: false,
    hasAlpha: true,
    interpolate: false,
    compatibility: 'exact',
} as const;

function createMockSender(id: number) {
    const emitter = new EventEmitter();
    let destroyed = false;
    return Object.assign(emitter, {
        id,
        isDestroyed: () => destroyed,
        destroy() {
            destroyed = true;
            emitter.emit('destroyed');
        },
        navigateMainFrame() {
            emitter.emit('did-start-navigation', {}, 'https://viewer.test/next', false, true);
        },
    });
}

describe('handlePdfPageImage', () => {
    let directory = '';
    let originalPath = '';

    beforeEach(async () => {
        vi.clearAllMocks();
        directory = await mkdtemp(join(tmpdir(), 'evb-page-image-handler-'));
        mocks.appTempDir = directory;
        await setDocumentStoreRootForTests(join(directory, 'store'));
        originalPath = join(directory, 'original.pdf');
        await writeFile(originalPath, '%PDF-1.7\n%%EOF\n');
        mocks.resolveOriginalBackedReadTransport.mockImplementation(mocks.actualReadTransport);
    });

    afterEach(async () => {
        await setDocumentStoreRootForTests(null);
        await rm(directory, { recursive: true, force: true });
    });

    it('decodes page images and unsupported outcomes through original-backed transport with revision fencing', async () => {
        const entry = await openDocumentFromFile(originalPath, { ownerWebContentsId: 7 });
        const revision = await getWorkingCopyRevision(entry.ref, 7);
        mocks.resolveExistingReadablePdfPath.mockResolvedValue(entry.ref);
        const pixelOutPath = join(directory, 'decoded-pixels.bin');
        mocks.runDesktopEngine
            .mockImplementationOnce(async () => {
                await writeFile(pixelOutPath, SAMPLE_PIXELS);
                return {
                    output: pixelOutPath,
                    report: { pageCount: 1, bytes: SAMPLE_PIXELS.byteLength, appended: false, data: SAMPLE_DECODED_REPORT },
                };
            })
            .mockResolvedValueOnce({
                output: null,
                report: { pageCount: 0, bytes: 0, appended: false, data: { status: 'unsupported', reason: 'not-supported' } },
            });

        const first = await handlePdfPageImage({ senderId: 7 }, entry.ref, {
            expectedDocumentRevisionToken: revision.token,
            request: SAMPLE_REQUEST,
        });
        expect(first).toEqual({ pixels: SAMPLE_PIXELS });
        await expect(stat(pixelOutPath)).rejects.toMatchObject({ code: 'ENOENT' });
        expect(mocks.runDesktopEngine).toHaveBeenCalledWith(
            {
                kind: 'pdf-operation',
                options: {
                    operation: 'decodePageImageFile',
                    afterPage: 0,
                    payload: { pageNumber: 2, resource: 'Im0', maxPixels: 4 },
                },
            },
            [originalPath],
            expect.objectContaining({ signal: expect.any(AbortSignal) }),
        );

        const second = await handlePdfPageImage({ senderId: 7 }, entry.ref, {
            expectedDocumentRevisionToken: revision.token,
            request: { ...SAMPLE_REQUEST, resource: 'ImUnsupported' },
        });
        expect(second).toEqual({ pixels: null });
    });

    it('rejects missing revision tokens and invalid image requests before touching the document', async () => {
        const entry = await openDocumentFromFile(originalPath, { ownerWebContentsId: 7 });
        const revision = await getWorkingCopyRevision(entry.ref, 7);

        await expect(
            handlePdfPageImage({ senderId: 7 }, entry.ref, {
                expectedDocumentRevisionToken: '' as TDocumentRevisionToken,
                request: SAMPLE_REQUEST,
            }),
        ).rejects.toThrow('Document revision token is required');

        const badRequests: unknown[] = [
            { ...SAMPLE_REQUEST, pageNumber: 0 },
            { ...SAMPLE_REQUEST, pageNumber: 0x1_0000_0000 },
            { ...SAMPLE_REQUEST, resource: '' },
            { ...SAMPLE_REQUEST, width: 0 },
            { ...SAMPLE_REQUEST, height: 32_769 },
            { pageNumber: 1, resource: 'Im0', width: 4097, height: 4097 },
            { ...SAMPLE_REQUEST, extra: true },
        ];
        for (const badRequest of badRequests) {
            await expect(
                handlePdfPageImage({ senderId: 7 }, entry.ref, {
                    expectedDocumentRevisionToken: revision.token,
                    request: badRequest as TPdfPageImageRequest,
                }),
            ).rejects.toThrow(RangeError);
        }

        expect(mocks.resolveExistingReadablePdfPath).not.toHaveBeenCalled();
        expect(mocks.runDesktopEngine).not.toHaveBeenCalled();
    });

    it('fences stale revisions both before and during an in-flight image decode', async () => {
        const entry = await openDocumentFromFile(originalPath, { ownerWebContentsId: 7 });
        const initialRevision = await getWorkingCopyRevision(entry.ref, 7);
        mocks.resolveExistingReadablePdfPath.mockResolvedValue(entry.ref);

        const updatedRevision = await commitDocumentMutation(entry, null, { kind: 'rewrite', source: originalPath }, 'native-mutation');
        await expect(
            handlePdfPageImage({ senderId: 7 }, entry.ref, {
                expectedDocumentRevisionToken: initialRevision.token,
                request: SAMPLE_REQUEST,
            }),
        ).rejects.toMatchObject({ code: 'STALE_REVISION' });
        expect(mocks.runDesktopEngine).not.toHaveBeenCalled();

        const started = Promise.withResolvers<void>();
        const release = Promise.withResolvers<void>();
        const pixelOutPath = join(directory, 'stale-pixels.bin');
        mocks.runDesktopEngine.mockImplementationOnce(async () => {
            started.resolve();
            await release.promise;
            await writeFile(pixelOutPath, SAMPLE_PIXELS);
            return {
                output: pixelOutPath,
                report: { pageCount: 1, bytes: SAMPLE_PIXELS.byteLength, appended: false, data: SAMPLE_DECODED_REPORT },
            };
        });

        const pending = handlePdfPageImage({ senderId: 7 }, entry.ref, {
            expectedDocumentRevisionToken: updatedRevision.token,
            request: SAMPLE_REQUEST,
        });
        await started.promise;
        await commitDocumentMutation(entry, null, { kind: 'rewrite', source: originalPath }, 'native-mutation');
        release.resolve();

        await expect(pending).rejects.toMatchObject({ code: 'STALE_REVISION' });
    });

    it('propagates original-backed drift errors from the read transport', async () => {
        const entry = await openDocumentFromFile(originalPath, { ownerWebContentsId: 7 });
        const revision = await getWorkingCopyRevision(entry.ref, 7);
        mocks.resolveExistingReadablePdfPath.mockResolvedValue(entry.ref);
        mocks.resolveOriginalBackedReadTransport.mockReturnValue({
            identity: { size: 15, modifiedAt: Date.now() },
            read: async () => {
                throw Object.assign(new Error('The original document changed after it was opened'), { code: 'SOURCE_BACKING_CHANGED' });
            },
        });

        await expect(
            handlePdfPageImage({ senderId: 7 }, entry.ref, {
                expectedDocumentRevisionToken: revision.token,
                request: SAMPLE_REQUEST,
            }),
        ).rejects.toMatchObject({ code: 'SOURCE_BACKING_CHANGED' });
        expect(mocks.runDesktopEngine).not.toHaveBeenCalled();
    });

    it('cancels an in-flight decode on sender navigation or destruction and rejects immediately for a destroyed sender', async () => {
        const entry = await openDocumentFromFile(originalPath, { ownerWebContentsId: 7 });
        const revision = await getWorkingCopyRevision(entry.ref, 7);
        mocks.resolveExistingReadablePdfPath.mockResolvedValue(entry.ref);

        const sender = createMockSender(7);
        const started = Promise.withResolvers<AbortSignal>();
        mocks.runDesktopEngine.mockImplementationOnce(
            (_job: unknown, _inputs: readonly string[], options: { signal: AbortSignal }) =>
                new Promise((_resolve, reject) => {
                    started.resolve(options.signal);
                    options.signal.addEventListener(
                        'abort',
                        () => reject(options.signal.reason instanceof Error ? options.signal.reason : new Error('aborted')),
                        { once: true },
                    );
                }),
        );

        const pending = handlePdfPageImage({ senderId: 7, sender: sender as unknown as Electron.WebContents }, entry.ref, {
            expectedDocumentRevisionToken: revision.token,
            request: SAMPLE_REQUEST,
        });
        const signal = await started.promise;
        expect(signal.aborted).toBe(false);
        sender.navigateMainFrame();
        expect(signal.aborted).toBe(true);

        const error = await pending.catch((caught: unknown) => caught);
        expect(isAbortError(error)).toBe(true);

        sender.destroy();
        mocks.runDesktopEngine.mockClear();
        const destroyedError = await handlePdfPageImage({ senderId: 7, sender: sender as unknown as Electron.WebContents }, entry.ref, {
            expectedDocumentRevisionToken: revision.token,
            request: SAMPLE_REQUEST,
        }).catch((caught: unknown) => caught);
        expect(isAbortError(destroyedError)).toBe(true);
        expect(mocks.runDesktopEngine).not.toHaveBeenCalled();
    });

    it('discards staged tile pixels when the sender navigates before delivery', async () => {
        const entry = await openDocumentFromFile(originalPath, { ownerWebContentsId: 7 });
        const revision = await getWorkingCopyRevision(entry.ref, 7);
        mocks.resolveExistingReadablePdfPath.mockResolvedValue(entry.ref);

        const sender = createMockSender(7);
        mocks.runDesktopEngine.mockImplementationOnce(async (job: { options: { payload: { width: number; height: number } } }) => {
            const { width, height } = job.options.payload;
            const outputPath = join(directory, 'tile-abort-0.rgba');
            await writeFile(outputPath, new Uint8Array(width * height * 4));
            sender.navigateMainFrame();
            return { output: outputPath, report: { pageCount: 1, bytes: width * height * 4, appended: false, data: null } };
        });

        const error = await handlePdfPageImage({ senderId: 7, sender: sender as unknown as Electron.WebContents }, entry.ref, {
            expectedDocumentRevisionToken: revision.token,
            request: {
                pageNumber: 1,
                width: 2738,
                height: 6110,
                matrix: [2, 0, 0, -2, 0, 6110],
                opaque: true,
                intent: 'display',
            },
        }).catch((caught: unknown) => caught);
        expect(isAbortError(error)).toBe(true);
        await expect(stat(join(directory, 'tile-abort-0.rgba'))).rejects.toMatchObject({ code: 'ENOENT' });
    });
});
