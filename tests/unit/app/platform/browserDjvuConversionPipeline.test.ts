import { describe, expect, it, vi } from 'vitest';

import {
    getBrowserDjvuInfo,
    runBrowserDjvuConversion,
    resolveBrowserDjvuPdfRenderConcurrency,
    cancelBrowserDjvuConversion,
    onBrowserDjvuConversionProgress,
} from '@app/platform/browser-api/browserDjvuConversionPipeline';
import { runJob } from '@app/utils/jobs/runJob';
import { browserDocumentStore } from '@app/platform/browserDocumentStore';
import type { IFailureReceipt } from '@contracts/diagnostics/failureReceipt';
import { requireDocumentRef } from '@contracts/documentRef';
import { createRequestId, requireJobId } from '@contracts/shared';
import { requireEpochMs } from '@contracts/timestamps';

const mocks = vi.hoisted(() => ({
    createWorker: vi.fn(),
    getPageSizes: vi.fn(),
    getWorkerSource: vi.fn(),
    loggerError: vi.fn(),
    loggerInfo: vi.fn(),
    loggerWarn: vi.fn(),
    buildCompactPage: vi.fn(),
    combineWorker: vi.fn(),
    pageOps: vi.fn(),
    renderDjvuPage: vi.fn(),
}));

vi.mock('@app/platform/browser-api/createDjvuWorkerFromPath', () => ({
    createDjvuWorkerFromPath: mocks.createWorker,
    getDjvuWorkerPageSizes: mocks.getPageSizes,
    getBrowserDjvuWorkerSource: mocks.getWorkerSource,
}));
vi.mock('@app/utils/browserLogger', () => ({
    BrowserLogger: {
        error: mocks.loggerError,
        info: mocks.loggerInfo,
        warn: mocks.loggerWarn,
    },
}));
vi.mock('@app/platform/browser-api/browserPdfCombineWorkerClient', () => ({ runBrowserPdfCombineWorkerRequest: mocks.combineWorker }));
vi.mock('@app/platform/browser-api/browserPageOpsWorkerClient', () => ({ runBrowserPageOpsWorkerRequest: mocks.pageOps }));
vi.mock('@app/platform/browser-api/buildBrowserDjvuCompactPage', () => ({ buildBrowserDjvuCompactPage: mocks.buildCompactPage }));
vi.mock('@app/platform/browser-api/browserDjvuRasterizer', () => ({
    DjvuCanceledError: class DjvuCanceledError extends Error {
        public constructor() {
            super('DjVu conversion canceled');
            this.name = 'DjvuCanceledError';
        }
    },
    renderDjvuPage: mocks.renderDjvuPage,
    throwIfDjvuCanceled: (signal?: AbortSignal) => {
        if (signal?.aborted) {
            throw new Error('DjVu conversion canceled');
        }
    },
}));

const browserFailure: IFailureReceipt = {
    eventId: '0123456789abcdef0123456789abcdef' as IFailureReceipt['eventId'],
    code: 'UNCLASSIFIED_RENDERER_ERROR',
    occurredAt: requireEpochMs(1),
    severity: 'error',
};

describe('browserDjvuConversionPipeline', () => {
    it('caps browser DjVu page rendering concurrency by cores and page size', () => {
        const ordinaryPages = Array.from({ length: 10 }, () => ({
            width: 2_400,
            height: 3_200,
        }));

        expect(resolveBrowserDjvuPdfRenderConcurrency(ordinaryPages, 8)).toBe(3);
        expect(resolveBrowserDjvuPdfRenderConcurrency(ordinaryPages, 2)).toBe(1);
        expect(resolveBrowserDjvuPdfRenderConcurrency([ordinaryPages[0]!], 8)).toBe(1);
        expect(
            resolveBrowserDjvuPdfRenderConcurrency(
                [
                    {
                        width: 4_500,
                        height: 4_000,
                    },
                    {
                        width: 4_500,
                        height: 4_000,
                    },
                ],
                8,
            ),
        ).toBe(2);
        expect(
            resolveBrowserDjvuPdfRenderConcurrency(
                [
                    {
                        width: 6_000,
                        height: 6_000,
                    },
                    {
                        width: 6_000,
                        height: 6_000,
                    },
                ],
                8,
            ),
        ).toBe(1);
    });

    it('fails a conversion that keeps bookmarks when the outline cannot be read', async () => {
        const stat = vi.spyOn(browserDocumentStore, 'stat').mockResolvedValue({
            size: 1,
            modifiedAt: 1,
        });
        mocks.createWorker.mockResolvedValueOnce({
            getOutline: async () => {
                throw new Error('NAVM chunk could not be decoded');
            },
            terminate: vi.fn(),
        });
        mocks.getPageSizes.mockResolvedValueOnce([
            {
                width: 100,
                height: 100,
                dpi: 300,
            },
        ]);
        mocks.buildCompactPage.mockResolvedValueOnce({
            route: 'photo',
            spec: {
                kind: 'image',
                pageSize: {
                    widthPoints: 72,
                    heightPoints: 72,
                },
                image: {
                    fileName: 'page.ppm',
                    data: new Uint8Array([0x50, 0x36]),
                },
            },
        });
        mocks.combineWorker.mockResolvedValueOnce({ data: new Uint8Array([0x25, 0x50, 0x44, 0x46]) });

        try {
            await expect(
                runBrowserDjvuConversion(
                    requireDocumentRef('browser://documents/book.djvu'),
                    requireDocumentRef('browser://documents/output.pdf'),
                    {
                        jobId: requireJobId('djvu-outline-unreadable'),
                        pdfStrategy: 'compact-djvu-aware',
                        preserveBookmarks: true,
                    },
                ),
            ).resolves.toMatchObject({
                success: false,
                error: expect.stringContaining('NAVM'),
            });
        } finally {
            stat.mockRestore();
        }
    });

    it('reports text that only an unsampled middle page carries', async () => {
        // First, middle and last pages of five are 1, 3 and 5; only page 2 has text.
        const pageTexts = ['', 'Only page two has a text layer', '', '', ''];
        vi.spyOn(browserDocumentStore, 'stat').mockResolvedValue({
            size: 1,
            modifiedAt: 7,
        });
        mocks.getPageSizes.mockResolvedValue(
            pageTexts.map(() => ({
                width: 100,
                height: 100,
                dpi: 300,
            })),
        );
        mocks.createWorker.mockResolvedValue({
            getOutline: async () => [],
            getMetadata: async () => ({}),
            pageHasText: async (pageNumber: number) => (pageTexts[pageNumber - 1] ?? '').trim().length > 0,
            getPageText: async (pageNumber: number) => ({
                text: pageTexts[pageNumber - 1] ?? '',
                pageWidth: 100,
                pageHeight: 100,
                zones: [],
            }),
            terminate: vi.fn(),
        });

        await expect(getBrowserDjvuInfo(requireDocumentRef('browser://documents/text-on-page-two.djvu'))).resolves.toMatchObject({
            pageCount: 5,
            hasText: true,
        });
    });

    it('reports omitted source text only for exported pages that carry text, scanning each file version once', async () => {
        // Only page 2 of three carries a text layer.
        const pageTexts = ['', 'Page two text', ''];
        const pageHasText = vi.fn(async (pageNumber: number) => (pageTexts[pageNumber - 1] ?? '').length > 0);
        const worker = {
            getOutline: async () => [],
            pageHasText,
            terminate: vi.fn(),
        };
        let workerSource = {
            size: 3,
            modifiedAt: 3,
        };
        const sourceRef = requireDocumentRef('browser://documents/notice.djvu');
        mocks.getWorkerSource.mockImplementation((openedWorker: unknown) => (openedWorker === worker ? workerSource : undefined));
        mocks.getPageSizes.mockResolvedValue(pageTexts.map(() => ({ width: 100, height: 100, dpi: 300 })));
        mocks.createWorker.mockResolvedValue(worker);
        mocks.buildCompactPage.mockResolvedValue({
            route: 'photo',
            spec: {
                kind: 'image',
                pageSize: { widthPoints: 72, heightPoints: 72 },
                image: { fileName: 'page.ppm', data: new Uint8Array([1]) },
            },
        });
        mocks.renderDjvuPage.mockResolvedValue({
            bytes: new Uint8Array([0xff, 0xd8, 0xff, 0xd9]),
            width: 100,
            height: 100,
            dpi: 300,
        });
        mocks.combineWorker.mockResolvedValue({ data: new Uint8Array([0x25, 0x50, 0x44, 0x46]) });
        mocks.pageOps.mockResolvedValue({ status: 'written', data: new Uint8Array([0x25, 0x50, 0x44, 0x46]) });
        let exportCount = 0;
        const exportPages = async (
            pdfStrategy: 'direct' | 'compact-djvu-aware',
            pageNumbers: readonly number[] | undefined,
            reportSourceText: boolean,
        ) => {
            exportCount += 1;
            const outputRef = await browserDocumentStore.createStoredDocument(`notice-${exportCount}.pdf`, new Uint8Array(), {
                mimeType: 'application/pdf',
                saveKind: 'pdf',
                kind: 'output',
                retention: 'transient',
            });
            try {
                const result = await runBrowserDjvuConversion(
                    sourceRef,
                    outputRef,
                    {
                        jobId: requireJobId(`djvu-notice-${exportCount}`),
                        pdfStrategy,
                        preserveBookmarks: false,
                    },
                    pageNumbers,
                    { reportSourceText },
                );
                expect(result).toMatchObject({ success: true });
                return result;
            } finally {
                await browserDocumentStore.remove(outputRef).catch(() => undefined);
            }
        };
        const scannedPages = () => pageHasText.mock.calls.map(([pageNumber]) => pageNumber);

        try {
            for (const pdfStrategy of ['direct', 'compact-djvu-aware'] as const) {
                expect(await exportPages(pdfStrategy, undefined, true)).toMatchObject({ notice: 'source-text-not-preserved' });
                expect(await exportPages(pdfStrategy, [2], true)).toMatchObject({ notice: 'source-text-not-preserved' });
                expect(await exportPages(pdfStrategy, [1, 3], true)).not.toHaveProperty('notice');
            }
            // The full scan stops at the first page with text; each page set of
            // the unchanged file is scanned once, whatever the strategy.
            expect(scannedPages()).toEqual([1, 2, 2, 1, 3]);

            // Print and combine do not ask for the notice, so a new file
            // version is not scanned for them.
            pageHasText.mockClear();
            workerSource = {
                size: 4,
                modifiedAt: 4,
            };
            for (const pdfStrategy of ['direct', 'compact-djvu-aware'] as const) {
                expect(await exportPages(pdfStrategy, undefined, false)).not.toHaveProperty('notice');
                expect(await exportPages(pdfStrategy, [2], false)).not.toHaveProperty('notice');
            }
            expect(pageHasText).not.toHaveBeenCalled();

            // The changed version is scanned when an export reports the notice.
            expect(await exportPages('direct', undefined, true)).toMatchObject({ notice: 'source-text-not-preserved' });
            expect(scannedPages()).toEqual([1, 2]);
        } finally {
            mocks.getWorkerSource.mockReset();
            mocks.getPageSizes.mockReset();
            mocks.buildCompactPage.mockReset();
            mocks.renderDjvuPage.mockReset();
            mocks.combineWorker.mockReset();
            mocks.createWorker.mockReset();
            mocks.pageOps.mockReset();
        }
    });

    it('captures abort-related conversion faults instead of treating them as cancellation', async () => {
        const stat = vi.spyOn(browserDocumentStore, 'stat').mockResolvedValue({
            size: 1,
            modifiedAt: 1,
        });
        mocks.createWorker.mockRejectedValueOnce(new Error('Failed to abort PDF output cleanup'));
        mocks.loggerError.mockReturnValue(browserFailure);
        mocks.loggerError.mockClear();

        try {
            await expect(
                runBrowserDjvuConversion(
                    requireDocumentRef('browser://documents/book.djvu'),
                    requireDocumentRef('browser://documents/output.pdf'),
                    { jobId: requireJobId('djvu-convert-abort-wording-failure') },
                ),
            ).resolves.toMatchObject({
                success: false,
                error: 'Failed to abort PDF output cleanup',
                failure: browserFailure,
            });
            expect(mocks.loggerError).toHaveBeenCalledOnce();
        } finally {
            stat.mockRestore();
        }
    });

    it('does not create the compact output sink when WASM admission is canceled', async () => {
        const stat = vi.spyOn(browserDocumentStore, 'stat').mockResolvedValue({
            size: 1,
            modifiedAt: 1,
        });
        const getSaveTarget = vi.spyOn(browserDocumentStore, 'getSaveTarget');
        const worker = {
            doc: {
                getPagesSizes: () => ({
                    run: async () => [
                        {
                            width: 100,
                            height: 100,
                            dpi: 300,
                        },
                    ],
                }),
            },
            terminate: vi.fn(),
        };
        const admission = Promise.withResolvers<{ data: Uint8Array }>();
        mocks.createWorker.mockResolvedValueOnce(worker);
        mocks.getPageSizes.mockResolvedValueOnce([
            {
                width: 100,
                height: 100,
                dpi: 300,
            },
        ]);
        mocks.buildCompactPage.mockResolvedValueOnce({
            route: 'photo',
            spec: {
                kind: 'image',
                pageSize: {
                    widthPoints: 72,
                    heightPoints: 72,
                },
                image: {
                    fileName: 'page.ppm',
                    data: new Uint8Array([0x50, 0x36]),
                },
            },
        });
        mocks.combineWorker.mockImplementationOnce((_inputs, _options, signal?: AbortSignal) => {
            signal?.addEventListener('abort', () => admission.resolve({ data: new Uint8Array([0x25, 0x50, 0x44, 0x46]) }), { once: true });
            return admission.promise;
        });

        try {
            const jobId = requireJobId('djvu-compact-admission-cancel');
            const conversion = runBrowserDjvuConversion(
                requireDocumentRef('browser://documents/book.djvu'),
                requireDocumentRef('browser://documents/output.pdf'),
                {
                    jobId,
                    pdfStrategy: 'compact-djvu-aware',
                    preserveBookmarks: false,
                },
            );
            await vi.waitFor(() => expect(mocks.combineWorker).toHaveBeenCalledOnce());

            expect(cancelBrowserDjvuConversion(jobId)).toEqual({ canceled: true });
            await expect(conversion).resolves.toMatchObject({
                success: false,
                expected: {
                    kind: 'expected',
                    code: 'canceled',
                },
            });
            expect(getSaveTarget).not.toHaveBeenCalled();
        } finally {
            stat.mockRestore();
            getSaveTarget.mockRestore();
        }
    });

    it('writes compact pages in document order when a later page finishes first, reporting each in order', async () => {
        const stat = vi.spyOn(browserDocumentStore, 'stat').mockResolvedValue({
            size: 1,
            modifiedAt: 1,
        });
        const written: Uint8Array[] = [];
        const getSaveTarget = vi.spyOn(browserDocumentStore, 'getSaveTarget').mockResolvedValue({
            saveName: 'output.pdf',
            saveKind: 'pdf',
            saveHandle: {
                createWritable: async () => ({
                    write: async (chunk: ArrayBuffer) => {
                        written.push(new Uint8Array(chunk));
                    },
                    close: async () => {},
                    abort: async () => {},
                }),
            } as unknown as FileSystemFileHandle,
        });
        const replace = vi.spyOn(browserDocumentStore, 'replaceWithHandleBackedDocument').mockResolvedValue(undefined as never);
        const setRetention = vi.spyOn(browserDocumentStore, 'setRetention').mockResolvedValue(undefined as never);
        const unload = vi.spyOn(browserDocumentStore, 'unload').mockReturnValue(undefined as never);
        const page = {
            width: 100,
            height: 100,
            dpi: 300,
        };
        mocks.createWorker.mockResolvedValue({ terminate: vi.fn() });
        mocks.getPageSizes.mockResolvedValueOnce([page, page]);
        mocks.buildCompactPage.mockImplementation(async (_worker: unknown, pageNumber: number) => ({
            route: 'photo',
            spec: {
                kind: 'image',
                pageSize: {
                    widthPoints: 72,
                    heightPoints: 72,
                },
                image: {
                    fileName: `page-${pageNumber}.ppm`,
                    data: new Uint8Array([pageNumber]),
                },
            },
        }));
        // Page 1 encodes only after page 2 has finished, on a device with lanes for both.
        vi.stubGlobal('navigator', { hardwareConcurrency: 8 });
        const pageTwoEncoded = Promise.withResolvers<void>();
        mocks.combineWorker.mockImplementation(
            async (_type: string, payload: { wasmImagePreprocessing: { pageSpecs: Array<{ image: { fileName: string } }> } }) => {
                const fileName = payload.wasmImagePreprocessing.pageSpecs[0]!.image.fileName;
                if (fileName === 'page-1.ppm') {
                    await pageTwoEncoded.promise;
                } else {
                    pageTwoEncoded.resolve();
                }
                return { data: new TextEncoder().encode(`[${fileName}]`) };
            },
        );
        mocks.pageOps.mockImplementation(async (_type: string, payload: { sources: Blob[] }) => ({
            status: 'written',
            data: new TextEncoder().encode((await Promise.all(payload.sources.map((source) => source.text()))).join('')),
        }));
        const requestId = createRequestId('djvu-convert');
        const shown: string[] = [];
        const conversion = Promise.withResolvers<unknown>();
        const run = runJob(
            {
                onProgress: onBrowserDjvuConversionProgress,
                onComplete: () => () => {},
                cancel: async () => null,
            },
            {
                requestId,
                onProgress: (progress) => shown.push(`${progress.phase} ${progress.percent}%`),
                start: async () => {
                    void runBrowserDjvuConversion(
                        requireDocumentRef('browser://documents/book.djvu'),
                        requireDocumentRef('browser://documents/output.pdf'),
                        {
                            jobId: requireJobId('djvu-progress'),
                            requestId,
                            pdfStrategy: 'compact-djvu-aware',
                            preserveBookmarks: false,
                        },
                    ).then(conversion.resolve, conversion.reject);
                },
            },
        );

        try {
            await expect(conversion.promise).resolves.toMatchObject({ success: true });
            expect(new TextDecoder().decode(Uint8Array.from(written.flatMap((chunk) => [...chunk])))).toBe('[page-1.ppm][page-2.ppm]');
            expect(shown).toEqual(['loading 0%', 'converting 0%', 'converting 45%', 'converting 90%', 'assembling 90%', 'assembling 100%']);
        } finally {
            void run.cancel();
            vi.unstubAllGlobals();
            mocks.buildCompactPage.mockReset();
            mocks.combineWorker.mockReset();
            mocks.createWorker.mockReset();
            mocks.pageOps.mockReset();
            stat.mockRestore();
            getSaveTarget.mockRestore();
            replace.mockRestore();
            setRetention.mockRestore();
            unload.mockRestore();
        }
    });

    it('maps nested DjVu bookmarks to output indices, preserves null destinations for omitted pages', async () => {
        const stat = vi.spyOn(browserDocumentStore, 'stat').mockResolvedValue({
            size: 1,
            modifiedAt: 1,
        });
        const getSaveTarget = vi.spyOn(browserDocumentStore, 'getSaveTarget').mockResolvedValue({
            saveName: 'output.pdf',
            saveKind: 'pdf',
            saveHandle: {
                createWritable: async () => ({
                    write: async () => {},
                    close: async () => {},
                    abort: async () => {},
                }),
            } as unknown as FileSystemFileHandle,
        });
        const replace = vi.spyOn(browserDocumentStore, 'replaceWithHandleBackedDocument').mockResolvedValue(undefined as never);
        const setRetention = vi.spyOn(browserDocumentStore, 'setRetention').mockResolvedValue(undefined as never);
        const unload = vi.spyOn(browserDocumentStore, 'unload').mockReturnValue(undefined as never);

        const totalPages = 5_000;
        const bookmarkCount = 2_000;
        const outline = [
            {
                title: 'Omitted Front Matter',
                url: '#1',
                children: [
                    {
                        title: 'First Included',
                        url: '#10',
                        children: [],
                    },
                ],
            },
            ...Array.from({ length: bookmarkCount - 1 }, (_, index) => ({
                title: `Chapter ${index + 1}`,
                url: `#${10 + ((index * 2) % 4_990)}`,
                children: [],
            })),
        ];

        mocks.createWorker.mockResolvedValue({
            getOutline: async () => outline,
            getPageNumberByUrl: async (url: string) => Number(url.slice(1)),
            terminate: vi.fn(),
        });
        mocks.getPageSizes.mockResolvedValueOnce(
            Array.from({ length: totalPages }, () => ({
                width: 100,
                height: 100,
                dpi: 300,
            })),
        );
        mocks.buildCompactPage.mockImplementation(async (_worker: unknown, pageNumber: number) => ({
            route: 'photo',
            spec: {
                kind: 'image',
                pageSize: {
                    widthPoints: 72,
                    heightPoints: 72,
                },
                image: {
                    fileName: `page-${pageNumber}.ppm`,
                    data: new Uint8Array([1]),
                },
            },
        }));
        mocks.combineWorker.mockResolvedValue({ data: new Uint8Array([1]) });
        mocks.pageOps.mockResolvedValue({
            status: 'written',
            data: new Uint8Array([0x25, 0x50, 0x44, 0x46]),
        });
        let capturedBookmarks: ReadonlyArray<{
            readonly title: string;
            readonly pageIndex: number | null;
            readonly items: ReadonlyArray<{
                readonly title: string;
                readonly pageIndex: number | null;
            }>;
        }> = [];
        const pdfPageEngine = await import('@app/platform/browser/pdfPageEngine');
        const appendMutations = vi.spyOn(pdfPageEngine, 'appendPdfMutationsToBytes').mockImplementation(async (data, request) => {
            if (request.mutations.bookmarks?.items) {
                capturedBookmarks = request.mutations.bookmarks.items;
            }
            return {
                pageCount: totalPages - 9,
                length: data.byteLength,
                identityBindings: [],
                sha256: '0'.repeat(64),
                data: new Uint8Array(data),
            };
        });

        const shown: string[] = [];
        const stopProgress = onBrowserDjvuConversionProgress((progress) => {
            if (progress.jobId === 'djvu-bookmarks-scale') {
                shown.push(`${progress.phase} ${progress.percent}%`);
            }
        });
        try {
            const includedPages = Array.from({ length: totalPages - 9 }, (_, index) => index + 10);
            const result = await runBrowserDjvuConversion(
                requireDocumentRef('browser://documents/book.djvu'),
                requireDocumentRef('browser://documents/output.pdf'),
                {
                    jobId: requireJobId('djvu-bookmarks-scale'),
                    pdfStrategy: 'compact-djvu-aware',
                    preserveBookmarks: true,
                },
                includedPages,
            );

            expect(result).toMatchObject({ success: true });
            expect(shown.slice(-3)).toEqual(['assembling 90%', 'bookmarks 95%', 'bookmarks 100%']);
            expect(capturedBookmarks).toHaveLength(bookmarkCount);
            expect(capturedBookmarks[0]?.title).toBe('Omitted Front Matter');
            expect(capturedBookmarks[0]?.pageIndex).toBeNull();
            expect(capturedBookmarks[0]?.items[0]?.title).toBe('First Included');
            expect(capturedBookmarks[0]?.items[0]?.pageIndex).toBe(0);
            expect(capturedBookmarks[1]?.pageIndex).toBe(0);
            expect(capturedBookmarks[2]?.pageIndex).toBe(2);
        } finally {
            stopProgress();
            appendMutations.mockRestore();
            mocks.buildCompactPage.mockReset();
            mocks.combineWorker.mockReset();
            mocks.createWorker.mockReset();
            mocks.pageOps.mockReset();
            stat.mockRestore();
            getSaveTarget.mockRestore();
            replace.mockRestore();
            setRetention.mockRestore();
            unload.mockRestore();
        }
    });

    it('persists the picked output file handle durably during conversion finalization before opening', async () => {
        const { fileHandleStore } = await import('@app/platform/browser/browserFileHandleStore');
        const { browserDocumentRefId } = await import('@app/platform/browser/browserDocumentRefs');
        const persisted = new Map<string, { handle: FileSystemFileHandle; name: string }>();
        const putSpy = vi.spyOn(fileHandleStore, 'put').mockImplementation(async (key, value) => {
            persisted.set(key, value);
        });
        const getSpy = vi.spyOn(fileHandleStore, 'get').mockImplementation(async (key) => persisted.get(key));
        const writtenChunks: Uint8Array[] = [];
        const saveHandle = {
            kind: 'file',
            name: 'converted-handle.pdf',
            getFile: async () => new File([Uint8Array.from(writtenChunks.flatMap((chunk) => [...chunk]))], 'converted-handle.pdf'),
            createWritable: async () => ({
                write: async (chunk: ArrayBuffer | Uint8Array) => {
                    writtenChunks.push(chunk instanceof Uint8Array ? chunk.slice() : new Uint8Array(chunk).slice());
                },
                close: async () => {},
                abort: async () => {},
            }),
        } as unknown as FileSystemFileHandle;
        const outputRef = await browserDocumentStore.createStoredDocument('converted-handle.pdf', new Uint8Array(), {
            mimeType: 'application/pdf',
            saveKind: 'pdf',
            kind: 'output',
            retention: 'transient',
            saveHandle,
        });
        const stat = vi.spyOn(browserDocumentStore, 'stat').mockResolvedValue({
            size: 1,
            modifiedAt: 1,
        });
        mocks.createWorker.mockResolvedValue({ terminate: vi.fn() });
        mocks.getPageSizes.mockResolvedValueOnce([{ width: 100, height: 100, dpi: 300 }]);
        mocks.buildCompactPage.mockResolvedValueOnce({
            route: 'photo',
            spec: {
                kind: 'image',
                pageSize: { widthPoints: 72, heightPoints: 72 },
                image: { fileName: 'page-1.ppm', data: new Uint8Array([1]) },
            },
        });
        mocks.combineWorker.mockResolvedValue({ data: new Uint8Array([0x25, 0x50, 0x44, 0x46]) });
        mocks.pageOps.mockResolvedValue({ status: 'written', data: new Uint8Array([0x25, 0x50, 0x44, 0x46]) });

        try {
            const result = await runBrowserDjvuConversion(
                requireDocumentRef('browser://documents/book.djvu'),
                outputRef,
                {
                    jobId: requireJobId('djvu-handle-durable-persist'),
                    pdfStrategy: 'compact-djvu-aware',
                    preserveBookmarks: false,
                },
                [1],
            );

            expect(result).toMatchObject({ success: true });
            expect((await browserDocumentStore.requireEntry(outputRef)).retention).toBe('durable');
            expect(persisted.get(browserDocumentRefId(outputRef))?.handle).toBe(saveHandle);
        } finally {
            await browserDocumentStore.remove(outputRef).catch(() => undefined);
            putSpy.mockRestore();
            getSpy.mockRestore();
            stat.mockRestore();
            mocks.buildCompactPage.mockReset();
            mocks.combineWorker.mockReset();
            mocks.createWorker.mockReset();
            mocks.pageOps.mockReset();
        }
    });
});
