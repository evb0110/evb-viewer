import { EventEmitter } from 'node:events';
import { mkdtemp, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { PDF_PAGE_DISPLAY_LIST_MAX_JSON_BYTES } from '@contracts/desktopPdfPageOps';
import type { TDocumentRevisionToken } from '@contracts/documentRevision';
import type { TPdfPageDisplayList } from '@contracts/pdfPageDisplayList';
import {
    commitDocumentMutation,
    getWorkingCopyRevision,
    openDocumentFromFile,
    setDocumentStoreRootForTests,
} from '@electron/file-access/documentStore';
import { handlePdfPageDisplayList } from '@electron/features/documents/main/nativePdfMetadata';
import { isAbortError } from '@electron/utils/abort';
import type * as TAppTempDir from '@electron/utils/appTempDir';

const mocks = vi.hoisted(() => ({
    appTempDir: '',
    binaryPath: '/tools/evb-pdf-page-ops.wasm' as string | null,
    resolveExistingReadablePdfPath: vi.fn(),
    resolveOriginalBackedReadTransport: vi.fn(),
    actualReadTransport: null as unknown as (...args: unknown[]) => unknown,
    runDesktopPageOpsWasm: vi.fn(),
}));

vi.mock('electron', () => ({
    app: { getPath: () => mocks.appTempDir },
    webContents: { fromId: () => undefined },
}));

vi.mock('@electron/utils/appTempDir', async (importOriginal) => ({
    ...(await importOriginal<typeof TAppTempDir>()),
    getAppTempDir: () => mocks.appTempDir,
}));

vi.mock('@electron/features/page-ops/public/nativePageOpsPath', () => ({
    resolveNativePageOpsPath: () => mocks.binaryPath,
    readNativePdfCatalogPart: vi.fn(),
}));

vi.mock('@electron/features/documents/main/documentFilePathResolution', () => ({
    resolveExistingReadablePdfPath: mocks.resolveExistingReadablePdfPath,
}));

vi.mock('@electron/features/documents/main/documentFileReadHandlers', async (importOriginal) => {
    const actual = await importOriginal<Record<string, (...args: unknown[]) => unknown>>();
    mocks.actualReadTransport = actual.resolveDocumentReadTransport!;
    return { ...actual, resolveDocumentReadTransport: (...args: unknown[]) => mocks.resolveOriginalBackedReadTransport(...args) };
});

vi.mock('@electron/native-tools/pdfPageOpsWorkerClient', () => ({
    runDesktopPageOpsWasm: mocks.runDesktopPageOpsWasm,
}));

const SAMPLE_COMMANDS: TPdfPageDisplayList = [
    { op: 'save' },
    { op: 'setStrokeColor', rgb: [0, 128, 255] },
    { op: 'paint', path: { ops: [0, 1], coords: [0, 0, 50, 50] }, stroke: true },
    { op: 'restore' },
];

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

describe('handlePdfPageDisplayList', () => {
    let directory = '';
    let originalPath = '';

    beforeEach(async () => {
        vi.clearAllMocks();
        directory = await mkdtemp(join(tmpdir(), 'evb-display-list-handler-'));
        mocks.appTempDir = directory;
        mocks.binaryPath = '/tools/evb-pdf-page-ops.wasm';
        await setDocumentStoreRootForTests(join(directory, 'store'));
        originalPath = join(directory, 'original.pdf');
        await writeFile(originalPath, '%PDF-1.7\n%%EOF\n');
        mocks.resolveOriginalBackedReadTransport.mockImplementation(mocks.actualReadTransport);
    });

    afterEach(async () => {
        await setDocumentStoreRootForTests(null);
        await rm(directory, { recursive: true, force: true });
    });

    it('reads display lists and null outcomes through original-backed transport with revision fencing', async () => {
        const entry = await openDocumentFromFile(originalPath, { ownerWebContentsId: 7 });
        const revision = await getWorkingCopyRevision(entry.ref, 7);
        mocks.resolveExistingReadablePdfPath.mockResolvedValue(entry.ref);
        mocks.runDesktopPageOpsWasm.mockResolvedValueOnce({ commands: SAMPLE_COMMANDS }).mockResolvedValueOnce({ commands: null });

        const first = await handlePdfPageDisplayList({ senderId: 7 }, entry.ref, {
            expectedDocumentRevisionToken: revision.token,
            pageNumber: 2,
        });
        expect(first).toEqual({ commands: SAMPLE_COMMANDS });
        expect(mocks.runDesktopPageOpsWasm).toHaveBeenCalledWith(
            '/tools/evb-pdf-page-ops.wasm',
            { kind: 'readPageDisplayList', inputPath: originalPath, pageNumber: 2 },
            expect.objectContaining({
                maxResponseBytes: PDF_PAGE_DISPLAY_LIST_MAX_JSON_BYTES,
                commandLabel: 'evb-pdf-page-ops(read-page-display-list)',
                signal: expect.any(AbortSignal),
                cancelGroup: expect.stringMatching(/^pdf-page-display-list:/u),
            }),
        );

        const second = await handlePdfPageDisplayList({ senderId: 7 }, entry.ref, {
            expectedDocumentRevisionToken: revision.token,
            pageNumber: 3,
        });
        expect(second).toEqual({ commands: null });
    });

    it('rejects missing revision tokens and invalid page numbers before touching the document', async () => {
        const entry = await openDocumentFromFile(originalPath, { ownerWebContentsId: 7 });
        const revision = await getWorkingCopyRevision(entry.ref, 7);

        await expect(
            handlePdfPageDisplayList({ senderId: 7 }, entry.ref, {
                expectedDocumentRevisionToken: '' as TDocumentRevisionToken,
                pageNumber: 1,
            }),
        ).rejects.toThrow('Document revision token is required');

        for (const badPage of [0, -1, 1.5, Number.NaN, 0x1_0000_0000]) {
            await expect(
                handlePdfPageDisplayList({ senderId: 7 }, entry.ref, {
                    expectedDocumentRevisionToken: revision.token,
                    pageNumber: badPage,
                }),
            ).rejects.toThrow(RangeError);
        }

        expect(mocks.resolveExistingReadablePdfPath).not.toHaveBeenCalled();
        expect(mocks.runDesktopPageOpsWasm).not.toHaveBeenCalled();
    });

    it('fences stale revisions both before and during an in-flight display list read', async () => {
        const entry = await openDocumentFromFile(originalPath, { ownerWebContentsId: 7 });
        const initialRevision = await getWorkingCopyRevision(entry.ref, 7);
        mocks.resolveExistingReadablePdfPath.mockResolvedValue(entry.ref);

        // Pre-read stale revision check.
        const updatedRevision = await commitDocumentMutation(entry, null, { kind: 'rewrite', source: originalPath }, 'native-mutation');
        await expect(
            handlePdfPageDisplayList({ senderId: 7 }, entry.ref, {
                expectedDocumentRevisionToken: initialRevision.token,
                pageNumber: 1,
            }),
        ).rejects.toMatchObject({ code: 'STALE_REVISION' });
        expect(mocks.runDesktopPageOpsWasm).not.toHaveBeenCalled();

        // Mid-flight revision change invalidates the reply after read completes.
        const started = Promise.withResolvers<void>();
        const release = Promise.withResolvers<void>();
        mocks.runDesktopPageOpsWasm.mockImplementationOnce(async () => {
            started.resolve();
            await release.promise;
            return { commands: SAMPLE_COMMANDS };
        });

        const pending = handlePdfPageDisplayList({ senderId: 7 }, entry.ref, {
            expectedDocumentRevisionToken: updatedRevision.token,
            pageNumber: 1,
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
            handlePdfPageDisplayList({ senderId: 7 }, entry.ref, {
                expectedDocumentRevisionToken: revision.token,
                pageNumber: 1,
            }),
        ).rejects.toMatchObject({ code: 'SOURCE_BACKING_CHANGED' });
        expect(mocks.runDesktopPageOpsWasm).not.toHaveBeenCalled();
    });

    it('cancels an in-flight read on sender navigation or destruction and rejects immediately for a destroyed sender', async () => {
        const entry = await openDocumentFromFile(originalPath, { ownerWebContentsId: 7 });
        const revision = await getWorkingCopyRevision(entry.ref, 7);
        mocks.resolveExistingReadablePdfPath.mockResolvedValue(entry.ref);

        const sender = createMockSender(7);
        const started = Promise.withResolvers<AbortSignal>();
        mocks.runDesktopPageOpsWasm.mockImplementationOnce(
            (_binary: string, _req: unknown, options: { signal: AbortSignal }) =>
                new Promise((_resolve, reject) => {
                    started.resolve(options.signal);
                    options.signal.addEventListener(
                        'abort',
                        () => reject(options.signal.reason instanceof Error ? options.signal.reason : new Error('aborted')),
                        { once: true },
                    );
                }),
        );

        const pending = handlePdfPageDisplayList({ senderId: 7, sender: sender as unknown as Electron.WebContents }, entry.ref, {
            expectedDocumentRevisionToken: revision.token,
            pageNumber: 1,
        });
        const signal = await started.promise;
        expect(signal.aborted).toBe(false);
        sender.navigateMainFrame();
        expect(signal.aborted).toBe(true);

        const error = await pending.catch((caught: unknown) => caught);
        expect(isAbortError(error)).toBe(true);

        // Already-destroyed sender never starts PageOps.
        sender.destroy();
        mocks.runDesktopPageOpsWasm.mockClear();
        const destroyedError = await handlePdfPageDisplayList(
            { senderId: 7, sender: sender as unknown as Electron.WebContents },
            entry.ref,
            {
                expectedDocumentRevisionToken: revision.token,
                pageNumber: 1,
            },
        ).catch((caught: unknown) => caught);
        expect(isAbortError(destroyedError)).toBe(true);
        expect(mocks.runDesktopPageOpsWasm).not.toHaveBeenCalled();
    });

    it('fails clearly when the native PageOps binary is unavailable', async () => {
        const entry = await openDocumentFromFile(originalPath, { ownerWebContentsId: 7 });
        const revision = await getWorkingCopyRevision(entry.ref, 7);
        mocks.resolveExistingReadablePdfPath.mockResolvedValue(entry.ref);
        mocks.binaryPath = null;

        await expect(
            handlePdfPageDisplayList({ senderId: 7 }, entry.ref, {
                expectedDocumentRevisionToken: revision.token,
                pageNumber: 1,
            }),
        ).rejects.toThrow('Native page operations are required');
    });
});
