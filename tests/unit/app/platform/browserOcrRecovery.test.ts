import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { createStaleRevisionError } from '@contracts/documentMutationErrors';
import { requireDocumentRef } from '@contracts/documentRef';
import { requireDocumentRevisionToken } from '@contracts/documentRevision';
import { requirePageNumber } from '@contracts/pageNumbers';
import { OCR_LANGUAGE_MODEL_BYTES, OCR_LANGUAGE_MODEL_SHA256 } from '@contracts/ocrLanguages';

const MOCKED_MODULES = [
    '@app/platform/browser-api/browserOcrJob',
    '@app/platform/browser-api/browserOcrModels',
    '@app/platform/browser-api/browserPageOpsWorkerClient',
    '@app/platform/browser-api/loadBrowserPdfDocument',
    '@app/platform/browser-api/runBrowserEngine',
    '@app/platform/browserDocumentStore',
    '@app/platform/browser/browserStagedArtifact',
    '@app/platform/androidShell',
] as const;

const SOURCE_BYTES = new TextEncoder().encode('%PDF-1.7\nbody\n%%EOF\n');
const APPEND_BYTES = new TextEncoder().encode('\n%ocr-layer\n%%EOF\n');

function makeIncrementalOutput() {
    const merged = new Uint8Array(SOURCE_BYTES.byteLength + APPEND_BYTES.byteLength);
    merged.set(SOURCE_BYTES, 0);
    merged.set(APPEND_BYTES, SOURCE_BYTES.byteLength);
    return new Blob([merged], { type: 'application/pdf' });
}

function mockBrowserOcrHost(
    options: {
        android?: boolean;
        preflight?: Record<string, unknown>;
        run?: Record<string, unknown>;
        runOutput?: Blob | null;
        ensureModel?: (code: string) => Promise<void>;
        assertRevisionError?: () => Error;
        onEngineCall?: (
            job: { kind: string; options: Record<string, unknown> },
            inputs: readonly Blob[],
            opts?: { onProgress?: (c: number, t: number) => void },
        ) => void;
    } = {},
) {
    const ensureModel = vi.fn(options.ensureModel ?? (async () => undefined));
    const readCachedModel = vi.fn(async (code: string) => new TextEncoder().encode(`model:${code}`));
    const runBrowserEngine = vi.fn(
        async (
            job: { kind: string; options: Record<string, unknown> },
            inputs: readonly Blob[],
            engineOptions?: { signal?: AbortSignal; onProgress?: (completed: number, total: number) => void },
        ) => {
            engineOptions?.signal?.throwIfAborted();
            options.onEngineCall?.(job, inputs, engineOptions);
            if (job.options.selectOnly) {
                return {
                    output: null,
                    report: {
                        outcome: 'selected',
                        pageCount: 2,
                        requestedPages: 2,
                        recognizedPages: 0,
                        neededModels: ['eng'],
                        optionalModels: ['ita_old', 'fra'],
                        errors: [],
                        diagnostics: [],
                        omittedCount: 0,
                        ...options.preflight,
                    },
                };
            }
            engineOptions?.onProgress?.(1, 2);
            engineOptions?.onProgress?.(2, 2);
            return {
                output: options.runOutput !== undefined ? options.runOutput : makeIncrementalOutput(),
                report: {
                    outcome: 'written',
                    pageCount: 2,
                    requestedPages: 2,
                    recognizedPages: 2,
                    neededModels: ['eng'],
                    optionalModels: [],
                    errors: [],
                    diagnostics: [],
                    omittedCount: 0,
                    resultSha256: 'a'.repeat(64),
                    ...options.run,
                },
            };
        },
    );
    const writtenChunks: Array<{ offset: number; bytes: Uint8Array }> = [];
    const stageAppend = vi.fn(
        async (
            _ref: string,
            _token: string,
            append: (file: { writeAt(offset: number, bytes: Uint8Array): Promise<void> }, base: number) => Promise<number | null>,
        ) => {
            const len = await append(
                {
                    writeAt: async (offset, bytes) => {
                        writtenChunks.push({ offset, bytes });
                    },
                },
                SOURCE_BYTES.byteLength,
            );
            return len === null ? null : 'lease-1';
        },
    );
    const discardAppend = vi.fn(async () => undefined);

    vi.doMock('@app/platform/androidShell', () => ({
        isInstalledAndroidApp: () => options.android === true,
    }));
    vi.doMock('@app/platform/browser-api/runBrowserEngine', () => ({ runBrowserEngine }));
    vi.doMock('@app/platform/browser-api/browserOcrModels', async (importOriginal) => {
        const actual = await importOriginal<typeof import('@app/platform/browser-api/browserOcrModels')>();
        return {
            ...actual,
            ensureBrowserOcrModel: ensureModel,
            readCachedOcrModel: readCachedModel,
        };
    });
    vi.doMock('@app/platform/browserDocumentStore', () => ({
        BROWSER_DOCUMENT_CHUNK_SIZE: 64 * 1024,
        getBrowserDocumentFileName: () => 'book.pdf',
        browserDocumentStore: {
            keepsFiles: async () => true,
            assertDocumentRevisionCurrent: async () => {
                if (options.assertRevisionError) {
                    throw options.assertRevisionError();
                }
            },
            readableRevision: async () => ({
                token: 'drt1:browser:doc:1',
                blob: new Blob([SOURCE_BYTES], { type: 'application/pdf' }),
                instance: 1,
                byteRevision: 1,
            }),
            stageAppend,
            discardAppend,
            createStoredDocument: vi.fn(async () => requireDocumentRef('browser://documents/staged/out.pdf')),
            remove: vi.fn(async () => undefined),
        },
    }));

    return { ensureModel, readCachedModel, runBrowserEngine, stageAppend, discardAppend, writtenChunks };
}

describe('browser OCR job over evb-engine', () => {
    beforeEach(() => {
        vi.resetModules();
        vi.stubGlobal('navigator', { deviceMemory: 4, hardwareConcurrency: 4 });
    });

    afterEach(() => {
        for (const path of MOCKED_MODULES) {
            vi.doUnmock(path);
        }
        vi.unstubAllGlobals();
    });

    it('preflights with selectOnly and downloads no model when every selected page keeps existing text', async () => {
        const { ensureModel, readCachedModel, runBrowserEngine } = mockBrowserOcrHost({
            preflight: {
                outcome: 'no-pages-to-process',
                neededModels: [],
                optionalModels: [],
                diagnostics: [{ code: 'OCR_EXISTING_TEXT_SKIPPED', severity: 'info', message: 'kept', pageNumber: 1 }],
            },
        });
        const { runBrowserOcrJob } = await import('@app/platform/browser-api/browserOcrJob');

        const outcome = await runBrowserOcrJob({
            sourceRef: requireDocumentRef('browser://documents/skip/book.pdf'),
            selection: [{ pageNumber: requirePageNumber(1), languages: ['eng'] }],
            options: { supersessionPolicy: 'missing-only' },
            signal: new AbortController().signal,
            emit: vi.fn(),
        });

        expect(outcome).toEqual({
            kind: 'nothing-written',
            targeted: false,
            errors: [],
            diagnostics: [{ code: 'OCR_EXISTING_TEXT_SKIPPED', severity: 'info', message: 'kept', pageNumber: 1 }],
            omittedCount: 0,
        });
        expect(runBrowserEngine).toHaveBeenCalledTimes(1);
        expect(runBrowserEngine.mock.calls[0]?.[0]).toEqual({
            kind: 'ocr',
            options: {
                pages: { kind: 'pages', pages: [{ pageNumber: 1, languages: ['eng'] }] },
                models: [],
                selectOnly: true,
                supersessionPolicy: 'missing-only',
            },
        });
        expect(ensureModel).not.toHaveBeenCalled();
        expect(readCachedModel).not.toHaveBeenCalled();
    });

    it('downloads needed models + sublanguages and optional models on web, isolating optional model failures without failing the job', async () => {
        const { ensureModel, runBrowserEngine, writtenChunks } = mockBrowserOcrHost({
            preflight: {
                neededModels: ['ell'],
                optionalModels: ['ita_old', 'fra'],
            },
            ensureModel: async (code) => {
                if (code === 'ita_old') {
                    throw new Error('optional model offline');
                }
            },
        });
        const emit = vi.fn();
        const { runBrowserOcrJob } = await import('@app/platform/browser-api/browserOcrJob');

        const outcome = await runBrowserOcrJob({
            sourceRef: requireDocumentRef('browser://documents/web/book.pdf'),
            selection: { kind: 'all', pageCount: 2, languages: ['ell'] },
            options: { qualityProfile: 'accurate' },
            signal: new AbortController().signal,
            emit,
        });

        expect(outcome).toMatchObject({
            kind: 'written',
            stage: { kind: 'append', lease: 'lease-1' },
            sha256: 'a'.repeat(64),
        });
        expect(ensureModel.mock.calls.map(([code]) => code)).toEqual(expect.arrayContaining(['ell', 'grc', 'ita_old', 'fra']));
        expect(runBrowserEngine).toHaveBeenCalledTimes(2);
        const [realJob, realInputs] = runBrowserEngine.mock.calls[1]!;
        expect(realJob).toEqual({
            kind: 'ocr',
            options: {
                pages: { kind: 'all', pageCount: 2, languages: ['ell'] },
                models: ['ell', 'grc', 'fra'],
                qualityProfile: 'accurate',
            },
        });
        // Web sends [source, ...modelBlobs] corresponding 1-to-1 with options.models.
        expect(realInputs).toHaveLength(4);
        expect(writtenChunks).toHaveLength(1);
        expect(writtenChunks[0]!.offset).toBe(SOURCE_BYTES.byteLength);
        expect(emit).toHaveBeenCalledWith(
            expect.objectContaining({ phase: 'processing', processedCount: 2, totalPages: 2, phaseProgress: 100 }),
        );
    });

    it('sends only [source] to the real ocr engine call on installed Android while naming ready models in options.models', async () => {
        const { ensureModel, readCachedModel, runBrowserEngine } = mockBrowserOcrHost({
            android: true,
            preflight: {
                neededModels: ['eng'],
                optionalModels: ['ita_old', 'fra'],
            },
            ensureModel: async (code) => {
                if (code === 'fra') {
                    throw new Error('optional model unavailable');
                }
            },
        });
        const { runBrowserOcrJob } = await import('@app/platform/browser-api/browserOcrJob');

        const outcome = await runBrowserOcrJob({
            sourceRef: requireDocumentRef('browser://documents/android/book.pdf'),
            selection: { kind: 'all', pageCount: 2, languages: ['eng'] },
            options: {},
            signal: new AbortController().signal,
            emit: vi.fn(),
        });

        expect(outcome.kind).toBe('written');
        expect(ensureModel.mock.calls.map(([code]) => code)).toEqual(expect.arrayContaining(['eng', 'ita_old', 'fra']));
        expect(readCachedModel).not.toHaveBeenCalled();
        expect(runBrowserEngine).toHaveBeenCalledTimes(2);
        const [realJob, realInputs] = runBrowserEngine.mock.calls[1]!;
        expect(realJob.options.models).toEqual(['eng', 'ita_old']);
        expect(realInputs).toHaveLength(1);
    });

    it('fails with OCR_MODEL_DOWNLOAD_FAILED when a required model fails to download', async () => {
        mockBrowserOcrHost({
            preflight: { neededModels: ['eng'], optionalModels: [] },
            ensureModel: async () => {
                throw new Error('network offline');
            },
        });
        const { runBrowserOcrJob } = await import('@app/platform/browser-api/browserOcrJob');

        await expect(
            runBrowserOcrJob({
                sourceRef: requireDocumentRef('browser://documents/offline/book.pdf'),
                selection: [{ pageNumber: requirePageNumber(1), languages: ['eng'] }],
                options: {},
                signal: new AbortController().signal,
                emit: vi.fn(),
            }),
        ).rejects.toMatchObject({
            name: 'BrowserOcrJobError',
            code: 'OCR_MODEL_DOWNLOAD_FAILED',
        });
    });

    it('propagates stale revision and abort during browser OCR preflight', async () => {
        mockBrowserOcrHost({
            assertRevisionError: () =>
                createStaleRevisionError({
                    documentRef: requireDocumentRef('browser://documents/stale/book.pdf'),
                    expectedRevision: requireDocumentRevisionToken('drt1:browser:doc:1'),
                    actualRevision: requireDocumentRevisionToken('drt1:browser:doc:2'),
                }),
        });
        const { runBrowserOcrJob } = await import('@app/platform/browser-api/browserOcrJob');

        await expect(
            runBrowserOcrJob({
                sourceRef: requireDocumentRef('browser://documents/stale/book.pdf'),
                selection: [{ pageNumber: requirePageNumber(1), languages: ['eng'] }],
                options: {},
                signal: new AbortController().signal,
                emit: vi.fn(),
            }),
        ).rejects.toMatchObject({ code: 'STALE_REVISION' });

        const controller = new AbortController();
        controller.abort(new DOMException('OCR canceled', 'AbortError'));
        await expect(
            runBrowserOcrJob({
                sourceRef: requireDocumentRef('browser://documents/abort/book.pdf'),
                selection: [{ pageNumber: requirePageNumber(1), languages: ['eng'] }],
                options: {},
                signal: controller.signal,
                emit: vi.fn(),
            }),
        ).rejects.toMatchObject({ name: 'AbortError' });
    });
});

describe('browser OCR model cache self-heal', () => {
    const code = 'eng';
    const pinned = new Uint8Array(OCR_LANGUAGE_MODEL_BYTES[code]);
    for (let index = 0; index < pinned.byteLength; index += 1) {
        pinned[index] = (index * 31 + 17) & 0xff;
    }

    beforeEach(() => {
        vi.resetModules();
    });

    afterEach(() => {
        for (const path of MOCKED_MODULES) {
            vi.doUnmock(path);
        }
        vi.unstubAllGlobals();
    });

    /** A Cache Storage holding `stored` for the model, and a GitHub that serves `served`. */
    function stubModelStorage(stored: Uint8Array | null, served: Uint8Array) {
        const entries = new Map<string, Uint8Array>(stored ? [['model', stored]] : []);
        const fetchModel = vi.fn(async () => new Response(served.slice() as Uint8Array<ArrayBuffer>));
        vi.stubGlobal('fetch', fetchModel);
        vi.stubGlobal('navigator', {});
        vi.stubGlobal('caches', {
            open: async () => ({
                match: async () => {
                    const bytes = entries.get('model');
                    return bytes === undefined ? undefined : new Response(bytes.slice() as Uint8Array<ArrayBuffer>);
                },
                put: async (_url: string, response: Response) => {
                    entries.set('model', new Uint8Array(await response.arrayBuffer()));
                },
                delete: async () => entries.delete('model'),
            }),
        });
        // The pinned digest is the registry's; only these exact bytes have it.
        vi.doMock('@app/platform/browser/browserStagedArtifact', () => ({
            sha256Hex: async (bytes: Uint8Array) =>
                bytes.byteLength === pinned.byteLength && Buffer.compare(bytes, pinned) === 0 ? OCR_LANGUAGE_MODEL_SHA256[code] : 'damaged',
        }));
        return { entries, fetchModel };
    }

    it('lets a retry repair the model while a canceled repair is still reading the cache', async () => {
        const { fetchModel } = stubModelStorage(new Uint8Array([7]), pinned);
        const cache = await caches.open('models');
        const match = cache.match.bind(cache);
        const reading = Promise.withResolvers<void>();
        const resume = Promise.withResolvers<void>();
        vi.spyOn(cache, 'match')
            .mockImplementationOnce(match)
            .mockImplementationOnce(async (...args) => {
                const damaged = await match(...args);
                reading.resolve();
                await resume.promise;
                return damaged;
            });
        vi.stubGlobal('caches', { open: async () => cache });
        const { readCachedOcrModel } = await import('@app/platform/browser-api/browserOcrModels');
        const controller = new AbortController();
        const first = readCachedOcrModel(code, controller.signal);
        await reading.promise;
        controller.abort();
        try {
            await expect(first).rejects.toMatchObject({ name: 'AbortError' });
            expect((await readCachedOcrModel(code)).byteLength).toBe(pinned.byteLength);
        } finally {
            resume.resolve();
        }
        expect((await readCachedOcrModel(code)).byteLength).toBe(pinned.byteLength);
        expect(fetchModel).toHaveBeenCalledOnce();
    });

    it('downloads a damaged cached model again once and returns the pinned bytes', async () => {
        const damaged = new Uint8Array(pinned.byteLength).fill(7);
        const { entries, fetchModel } = stubModelStorage(damaged, pinned);
        const { readCachedOcrModel } = await import('@app/platform/browser-api/browserOcrModels');

        const first = await readCachedOcrModel(code);

        expect(first.byteLength).toBe(pinned.byteLength);
        expect(Buffer.compare(first, pinned)).toBe(0);
        expect(fetchModel).toHaveBeenCalledOnce();
        const cached = entries.get('model');
        expect(cached).toBeDefined();
        expect(cached!.byteLength).toBe(pinned.byteLength);
        expect(Buffer.compare(cached!, pinned)).toBe(0);
        // The healed entry now reads the full pinned bytes without another download.
        const second = await readCachedOcrModel(code);
        expect(second.byteLength).toBe(pinned.byteLength);
        expect(Buffer.compare(second, pinned)).toBe(0);
        expect(fetchModel).toHaveBeenCalledOnce();
    });

    it('fails the read when the download that heals it is not the pinned model', async () => {
        const damaged = new Uint8Array(pinned.byteLength).fill(7);
        const { entries, fetchModel } = stubModelStorage(damaged, new Uint8Array(pinned.byteLength + 1));
        const { readCachedOcrModel } = await import('@app/platform/browser-api/browserOcrModels');

        await expect(readCachedOcrModel(code)).rejects.toThrow('larger than the pinned model');
        expect(fetchModel).toHaveBeenCalledOnce();
        // The damaged entry is gone, so the next run downloads it again.
        expect(entries.has('model')).toBe(false);
    });

    it('prunes unpinned cached models on first cache open while preserving pinned entries', async () => {
        const { getOcrModelDownloadUrl } = await import('@contracts/ocrLanguages');
        const pinnedUrl = getOcrModelDownloadUrl(code);
        const staleUrl = 'https://raw.githubusercontent.com/tesseract-ocr/tessdata_best/oldref/eng.traineddata';
        const cacheStore = new Map<string, Uint8Array>([
            [pinnedUrl, pinned.slice()],
            [staleUrl, new Uint8Array([1, 2, 3])],
        ]);
        const keysFn = vi.fn(async () => [...cacheStore.keys()].map((url) => ({ url }) as Request));
        const deleteFn = vi.fn(async (request: Request | string) => {
            const key = typeof request === 'string' ? request : request.url;
            return cacheStore.delete(key);
        });
        vi.stubGlobal('navigator', {});
        vi.stubGlobal('caches', {
            open: async () => ({
                keys: keysFn,
                match: async (url: string) => {
                    const bytes = cacheStore.get(url);
                    return bytes === undefined ? undefined : new Response(bytes.slice() as Uint8Array<ArrayBuffer>);
                },
                put: async (url: string, response: Response) => {
                    cacheStore.set(url, new Uint8Array(await response.arrayBuffer()));
                },
                delete: deleteFn,
            }),
        });
        vi.doMock('@app/platform/browser/browserStagedArtifact', () => ({
            sha256Hex: async (bytes: Uint8Array) =>
                bytes.byteLength === pinned.byteLength && Buffer.compare(bytes, pinned) === 0 ? OCR_LANGUAGE_MODEL_SHA256[code] : 'damaged',
        }));

        const { readCachedOcrModel } = await import('@app/platform/browser-api/browserOcrModels');
        const bytes = await readCachedOcrModel(code);

        expect(bytes.byteLength).toBe(pinned.byteLength);
        expect(Buffer.compare(bytes, pinned)).toBe(0);
        expect(cacheStore.has(staleUrl)).toBe(false);
        expect(cacheStore.has(pinnedUrl)).toBe(true);
        // Memoized once per JS context: a second read does not re-scan keys().
        await readCachedOcrModel(code);
        expect(keysFn).toHaveBeenCalledOnce();
    });

    it('does not fail model reads when pruning unpinned cache entries rejects', async () => {
        const { getOcrModelDownloadUrl } = await import('@contracts/ocrLanguages');
        const pinnedUrl = getOcrModelDownloadUrl(code);
        const warnSpy = vi.spyOn(console, 'warn').mockImplementation(() => {});
        vi.stubGlobal('navigator', {});
        vi.stubGlobal('caches', {
            open: async () => ({
                keys: async () => {
                    throw new Error('cache keys unavailable');
                },
                match: async (url: string) => (url === pinnedUrl ? new Response(pinned.slice() as Uint8Array<ArrayBuffer>) : undefined),
                put: async () => {},
                delete: async () => false,
            }),
        });
        vi.doMock('@app/platform/browser/browserStagedArtifact', () => ({
            sha256Hex: async () => OCR_LANGUAGE_MODEL_SHA256[code],
        }));

        try {
            const { readCachedOcrModel } = await import('@app/platform/browser-api/browserOcrModels');
            const bytes = await readCachedOcrModel(code);
            expect(bytes.byteLength).toBe(pinned.byteLength);
            expect(warnSpy).toHaveBeenCalledOnce();
        } finally {
            warnSpy.mockRestore();
        }
    });
});

describe('browser document text catalog requests', () => {
    beforeEach(() => {
        vi.resetModules();
        vi.stubGlobal('Worker', function Worker() {});
    });

    afterEach(() => {
        for (const path of MOCKED_MODULES) {
            vi.doUnmock(path);
        }
        vi.unstubAllGlobals();
    });

    const ref = requireDocumentRef('browser://documents/catalog/book.pdf');
    const revision = requireDocumentRevisionToken('drt1:browser:doc:1');

    it('reads cropped-only authored text via whole-page catalog mode and preserves pure EVB OCR text when the page has no other glyphs', async () => {
        const textOptionsSeen: Array<Record<string, unknown> | undefined> = [];
        const opened: number[] = [];
        vi.doMock('@app/platform/browserDocumentStore', () => ({
            browserDocumentStore: {
                assertDocumentRevisionCurrent: async () => undefined,
                readableRevision: async (path: string, expected: { token: string }) => {
                    expect(path).toBe(ref);
                    expect(expected.token).toBe(revision);
                    return { blob: new Blob([new Uint8Array(10)]), token: revision, instance: 1, byteRevision: 1 };
                },
            },
        }));
        vi.doMock('@app/platform/browser-api/browserPageOpsWorkerClient', () => ({
            runBrowserPageOpsWorkerRequest: vi.fn(async () => ({
                format: 'evb-pdf-ocr-text-visibility',
                schemaVersion: 3,
                pages: [
                    {
                        pageNumber: 1,
                        evbOcrLayer: false,
                        paintedText: true,
                        hiddenText: false,
                        uncertain: null,
                        unsupported: null,
                        evbOcrLines: null,
                    },
                    {
                        pageNumber: 2,
                        evbOcrLayer: true,
                        paintedText: false,
                        hiddenText: false,
                        uncertain: null,
                        unsupported: null,
                        evbOcrLines: [{ block: 0, text: 'Pure EVB OCR survives', left: 10, right: 200, baseline: 100, size: 12 }],
                    },
                ],
            })),
        }));
        vi.doMock('@app/platform/browser-api/loadBrowserPdfDocument', () => ({
            loadBrowserPdfDocument: vi.fn(async () => ({
                numPages: 2,
                getPage: async (pageNumber: number) => {
                    opened.push(pageNumber);
                    return {
                        getTextContent: async (options?: Record<string, unknown>) => {
                            textOptionsSeen.push(options);
                            return {
                                items:
                                    pageNumber === 1 && options?.textBox === 'media'
                                        ? [{ str: 'CROPPED AUTHORED TEXT', dir: 'ltr', hasEOL: false }]
                                        : [],
                            };
                        },
                        cleanup: () => undefined,
                    };
                },
                loadingTask: { destroy: async () => undefined },
            })),
        }));

        const { browserOcrCapability } = await import('@app/platform/browser-api/browserOcrCapability');
        const snapshot = await browserOcrCapability.resolveDocumentTextCatalog(ref, revision);

        expect(snapshot.pageCount).toBe(2);
        expect(snapshot.pages).toEqual([
            expect.objectContaining({ pageNumber: 1, text: 'CROPPED AUTHORED TEXT', source: 'pdf-native' }),
            expect.objectContaining({
                pageNumber: 2,
                text: 'Pure EVB OCR survives',
                source: 'pdf-native',
                layout: { regions: [{ columns: [['Pure EVB OCR survives']], direction: 'ltr' }] },
            }),
        ]);
        // Page 2 uses the recognition order recorded in the EVB layer.
        expect(opened).toEqual([1]);
        expect(textOptionsSeen).toEqual([
            {
                textBox: 'media',
                applyActualText: true,
                includeAnnotationText: true,
                disableNormalization: true,
                omitUnmappedText: true,
            },
        ]);
    });

    it('writes finished page checkpoints with ocr-write when stopped on web, and skips ocr-write on close or zero pages', async () => {
        const stopController = new AbortController();
        const closeController = new AbortController();
        const engineJobs: Array<{ kind: string; options: Record<string, unknown>; inputCount: number }> = [];
        const phases: string[] = [];
        let finishedCallbackCalls = 0;

        const runBrowserEngine = vi.fn(
            async (
                job: { kind: string; options: Record<string, unknown> },
                inputs: readonly Blob[],
                engineOptions?: { signal?: AbortSignal; onCheckpoint?: (page: number, blob: Blob) => void },
            ) => {
                engineJobs.push({ kind: job.kind, options: job.options, inputCount: inputs.length });
                if (job.kind === 'ocr' && job.options.selectOnly) {
                    return {
                        output: null,
                        report: {
                            outcome: 'selected',
                            pageCount: 3,
                            requestedPages: 3,
                            recognizedPages: 0,
                            neededModels: ['eng'],
                            optionalModels: [],
                            errors: [],
                            diagnostics: [],
                            omittedCount: 0,
                        },
                    };
                }
                if (job.kind === 'ocr') {
                    engineOptions?.onCheckpoint?.(2, new Blob(['{"pageNumber":2}']));
                    engineOptions?.onCheckpoint?.(1, new Blob(['{"pageNumber":1}']));
                    stopController.abort(new DOMException('OCR was canceled', 'AbortError'));
                    throw stopController.signal.reason;
                }
                return {
                    output: makeIncrementalOutput(),
                    report: {
                        outcome: 'written',
                        pageCount: 3,
                        requestedPages: 2,
                        recognizedPages: 2,
                        neededModels: [],
                        optionalModels: [],
                        errors: [],
                        diagnostics: [],
                        omittedCount: 0,
                        resultSha256: 'b'.repeat(64),
                    },
                };
            },
        );
        mockBrowserOcrHost();
        vi.doMock('@app/platform/browser-api/runBrowserEngine', () => ({ runBrowserEngine }));

        const { runBrowserOcrJob } = await import('@app/platform/browser-api/browserOcrJob');
        const outcome = await runBrowserOcrJob({
            sourceRef: requireDocumentRef('browser://documents/stop/book.pdf'),
            selection: { kind: 'all', pageCount: 3, languages: ['eng'] },
            options: { supersessionPolicy: 'replace-evb' },
            signal: stopController.signal,
            closeSignal: closeController.signal,
            onFinishedPage: () => {
                finishedCallbackCalls += 1;
            },
            emit: (progress) => {
                if (progress.phase) {
                    phases.push(progress.phase);
                }
            },
        });

        expect(finishedCallbackCalls).toBe(2);
        expect(phases).toContain('stopping');
        expect(engineJobs.at(-1)).toEqual({
            kind: 'ocr-write',
            options: { pages: [1, 2], supersessionPolicy: 'replace-evb' },
            inputCount: 3,
        });
        expect(outcome).toMatchObject({
            kind: 'written',
            stopped: { done: 2, total: 3 },
        });

        // Closing the document aborts without writing a partial output.
        const closeStop = new AbortController();
        const closeAbort = new AbortController();
        closeAbort.abort(new DOMException('OCR was canceled', 'AbortError'));
        runBrowserEngine.mockImplementationOnce(async () => ({
            output: null,
            report: {
                outcome: 'selected',
                pageCount: 3,
                requestedPages: 3,
                recognizedPages: 0,
                neededModels: ['eng'],
                optionalModels: [],
                errors: [],
                diagnostics: [],
                omittedCount: 0,
            },
        }));
        runBrowserEngine.mockImplementationOnce(async (_job, _inputs, opts) => {
            opts?.onCheckpoint?.(1, new Blob(['{"pageNumber":1}']));
            closeStop.abort(new DOMException('OCR was canceled', 'AbortError'));
            throw closeStop.signal.reason;
        });
        await expect(
            runBrowserOcrJob({
                sourceRef: requireDocumentRef('browser://documents/stop/book.pdf'),
                selection: { kind: 'all', pageCount: 3, languages: ['eng'] },
                options: { supersessionPolicy: 'replace-evb' },
                signal: closeStop.signal,
                closeSignal: closeAbort.signal,
                emit: () => undefined,
            }),
        ).rejects.toThrow('OCR was canceled');
    });
});
