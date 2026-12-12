import {afterEach, beforeEach, describe, expect, it, vi} from 'vitest';
import {requireDocumentRef} from '@contracts/documentRef';
import {requireDocumentRevisionToken} from '@contracts/documentRevision';
import {requirePageNumber} from '@contracts/pageNumbers';
import {OCR_LANGUAGE_MODEL_BYTES, OCR_LANGUAGE_MODEL_SHA256} from '@contracts/ocrLanguages';
import {tesseractHocr} from '@tests/helpers/tesseractHocr';

const MOCKED_MODULES = [
    '@app/platform/browser-api/browserOcrEngineClient',
    '@app/platform/browser-api/browserOcrJob',
    '@app/platform/browser-api/browserOcrModels',
    '@app/platform/browser-api/browserOcrRaster',
    '@app/platform/browser-api/browserPageOpsWorkerClient',
    '@app/platform/browser-api/loadBrowserPdfjsDocument',
    '@app/platform/browserDocumentStore',
    '@app/platform/browser/browserStorePort',
    '@app/platform/browser/browserStagedArtifact',
    '@ocr-core/recognizeOcrPages',
] as const;

const TESSERACT_PAGE = {
    passes: [
        {
            stderr: '',
            outputs: [
                new TextEncoder().encode(
                    tesseractHocr(100, 100, [{lines: [{box: [10, 10, 30, 22], words: [{text: 'ok', box: [10, 10, 30, 22]}]}]}]),
                ),
            ],
        },
    ],
};

interface IFakePage {
    pageNumber: number;
    getTextContent(): Promise<{items: never[]}>;
    getViewport(): {width: number; height: number; userUnit: number};
    /** `sourceDpi` stands for the scan the page's operators draw. */
    getOperatorList(): Promise<{fnArray: never[]; argsArray: never[]; sourceDpi?: number}>;
    cleanup(): void;
}

/**
 * Mocks a browser OCR job's ports: PDF.js pages from `getPage`, a renderer
 * that records each page's DPI, an engine that reads one word, and a store
 * that records the appended page numbers.
 */
function mockBrowserOcrJobPorts(getPage: (pageNumber: number) => Promise<IFakePage>) {
    const rendered: Array<{pageNumber: number; dpi: number; image: unknown}> = [];
    const appended: number[][] = [];
    const ensureModel = vi.fn(async (_code: string) => undefined);
    vi.doMock('@app/platform/browser-api/browserOcrEngineClient', () => ({
        resolveBrowserOcrLanes: () => ({lanes: 1, preprocessLanes: 0}),
        getBrowserOcrRecognizeLaneCount: () => 2,
        preprocessBrowserOcrRaster: vi.fn(),
        runBrowserOcrEngine: vi.fn(async () => TESSERACT_PAGE),
    }));
    vi.doMock('@app/platform/browser-api/browserOcrModels', () => ({
        ensureBrowserOcrModel: ensureModel,
        readCachedOcrModel: vi.fn(async () => new Uint8Array([1])),
    }));
    vi.doMock('@app/platform/browser-api/browserOcrRaster', () => {
        const readPageSourceDpi = (operators: {sourceDpi?: number}, userUnit = 1) =>
            (operators.sourceDpi ?? 200) / (userUnit > 0 ? userUnit : 1);
        return {
            BROWSER_OCR_ANNOTATION_MODE: 1,
            getBrowserOcrRasterSize: () => ({width: 100, height: 100}),
            // Every page that lists its operators holds a 200 DPI scan, unless it says otherwise.
            readPageSourceDpi,
            readBrowserOcrPageSourceDpi: async (page: IFakePage, userUnit?: number) =>
                readPageSourceDpi(await page.getOperatorList(), userUnit),
            renderBrowserOcrRaster: vi.fn(async (page: IFakePage, dpi: number) => {
                const image = new Uint8Array([80, 54, 10, 49, 32, 49, 10, 50, 53, 53, 10, 0, 0, 0]);
                rendered.push({pageNumber: page.pageNumber, dpi, image});
                return {image};
            }),
        };
    });
    vi.doMock('@app/platform/browser-api/browserPageOpsWorkerClient', () => ({
        runBrowserPageOpsWorkerRequest: vi.fn(async () => ({format: 'evb-pdf-ocr-text-visibility', schemaVersion: 5, pages: []})),
    }));
    vi.doMock('@app/platform/browser-api/loadBrowserPdfjsDocument', () => ({
        loadBrowserPdfjsDocument: vi.fn(async () => ({getPage, loadingTask: {destroy: vi.fn(async () => undefined)}})),
    }));
    vi.doMock('@app/platform/browserDocumentStore', () => ({
        browserDocumentStore: {
            stores: async () => ({durable: null, memory: null}),
            getDocumentRevision: async () => ({token: 'drt1:browser:doc:1'}),
            readableBlob: async () => new Blob([new Uint8Array(100)]),
            stageAppend: async (_ref: string, _token: string, append: (file: unknown, base: number) => Promise<number | null>) =>
                (await append({}, 100)) === null ? null : 'lease-1',
            discardAppend: vi.fn(async () => undefined),
        },
    }));
    vi.doMock('@app/platform/browser/browserStorePort', () => ({
        appendPdfMutationsToStoreFile: vi.fn(
            async (_file: unknown, base: number, request: {instructions: {pages: Array<{pageNumber: number}>}}) => {
                appended.push(request.instructions.pages.map((page) => page.pageNumber));
                return {pageCount: request.instructions.pages.length, length: base + 50, identityBindings: [], sha256: 'a'.repeat(64)};
            },
        ),
    }));
    return {rendered, appended, ensureModel};
}

function fakePage(pageNumber: number, overrides: Partial<IFakePage> = {}): IFakePage {
    return {
        pageNumber,
        getTextContent: async () => ({items: []}),
        getViewport: () => ({width: 612, height: 792, userUnit: 1}),
        getOperatorList: async () => ({fnArray: [], argsArray: []}),
        cleanup: vi.fn(),
        ...overrides,
    };
}

function jobPages(count: number) {
    return Array.from({length: count}, (_, index) => ({pageNumber: requirePageNumber(index + 1), languages: ['eng']}));
}

describe('browser OCR job recovery', () => {
    beforeEach(() => {
        vi.resetModules();
        vi.stubGlobal('navigator', {deviceMemory: 4, hardwareConcurrency: 4});
    });

    afterEach(() => {
        for (const path of MOCKED_MODULES) {
            vi.doUnmock(path);
        }
        vi.unstubAllGlobals();
    });

    it('recognizes a page whose operators PDF.js cannot list at the job resolution instead of failing the job', async () => {
        const {rendered, appended} = mockBrowserOcrJobPorts(async (pageNumber) =>
            fakePage(pageNumber, {
                getOperatorList: async () => {
                    if (pageNumber === 2) {
                        throw new Error('Operator list exploded');
                    }
                    return {fnArray: [], argsArray: []};
                },
            }),
        );
        const {runBrowserOcrJob} = await import('@app/platform/browser-api/browserOcrJob');

        const outcome = await runBrowserOcrJob({
            sourceRef: requireDocumentRef('browser://documents/recovery/operators.pdf'),
            selection: jobPages(3),
            options: {supersessionPolicy: 'replace-all', replaceAllAcknowledged: true},
            signal: new AbortController().signal,
            emit: () => undefined,
        });

        expect(outcome.kind).toBe('written');
        expect(appended).toEqual([[1, 2, 3]]);
        // Page 2, whose scan is unknown, renders at the job's resolution, set by its siblings' 200 DPI scans.
        expect(rendered.map(({pageNumber, dpi}) => ({pageNumber, dpi}))).toEqual([
            {pageNumber: 1, dpi: 200},
            {pageNumber: 2, dpi: 200},
            {pageNumber: 3, dpi: 200},
        ]);
    });

    it('reports zero pages to recognize when every selected page keeps its own text, and downloads no model', async () => {
        const text = 'This page already carries a readable text layer that OCR keeps as it is.';
        const {ensureModel} = mockBrowserOcrJobPorts(async (pageNumber) =>
            fakePage(pageNumber, {getTextContent: async () => ({items: [{str: text, hasEOL: false}] as never[]})}),
        );
        const {runBrowserOcrJob} = await import('@app/platform/browser-api/browserOcrJob');
        const totals: number[] = [];

        const outcome = await runBrowserOcrJob({
            sourceRef: requireDocumentRef('browser://documents/recovery/all-kept.pdf'),
            selection: jobPages(3),
            options: {},
            signal: new AbortController().signal,
            emit: (progress) => totals.push(progress.totalPages),
        });

        expect(outcome.kind).toBe('nothing-written');
        expect(totals[0]).toBe(3);
        // The capability ends the run with the last counts it saw.
        expect(totals.at(-1)).toBe(0);
        expect(ensureModel).not.toHaveBeenCalled();
    });

    it('probes browser OCR pages in MediaBox + ActualText mode so cropped-only authored text keeps pages out of OCR across all policies', async () => {
        const requestedOptions: Array<Record<string, unknown> | undefined> = [];
        for (const supersessionPolicy of ['missing-only', 'replace-evb', 'replace-all'] as const) {
            const {ensureModel} = mockBrowserOcrJobPorts(async (pageNumber) =>
                fakePage(pageNumber, {
                    getTextContent: async (options?: Record<string, unknown>) => {
                        requestedOptions.push(options);
                        // Simulate a cropped-only authored page: visible view is empty, MediaBox has native text.
                        return {
                            items:
                                options?.textBox === 'media'
                                    ? ([{str: 'HIDDEN NATIVE', dir: 'ltr', hasEOL: false}] as never[])
                                    : ([] as never[]),
                        };
                    },
                }),
            );
            const {runBrowserOcrJob} = await import('@app/platform/browser-api/browserOcrJob');
            const outcome = await runBrowserOcrJob({
                sourceRef: requireDocumentRef(`browser://documents/recovery/cropped-${supersessionPolicy}.pdf`),
                selection: jobPages(1),
                options: {
                    supersessionPolicy,
                    ...(supersessionPolicy === 'replace-all' ? {replaceAllAcknowledged: true} : {}),
                },
                signal: new AbortController().signal,
                emit: () => undefined,
            });
            expect(outcome.kind).toBe('nothing-written');
            expect(ensureModel).not.toHaveBeenCalled();
        }
        expect(requestedOptions).toHaveLength(3);
        expect(
            requestedOptions.every(
                (options) =>
                    options?.textBox === 'media' &&
                    options?.applyActualText === true &&
                    options?.includeAnnotationText === true &&
                    options?.disableNormalization === true,
            ),
        ).toBe(true);
    });

    it('downloads only the models of the pages left to recognize, after selection', async () => {
        const text = 'This page already carries a readable text layer that OCR keeps as it is.';
        const {ensureModel, appended} = mockBrowserOcrJobPorts(async (pageNumber) =>
            fakePage(pageNumber, pageNumber === 1 ? {getTextContent: async () => ({items: [{str: text, hasEOL: false}] as never[]})} : {}),
        );
        const {runBrowserOcrJob} = await import('@app/platform/browser-api/browserOcrJob');

        const outcome = await runBrowserOcrJob({
            sourceRef: requireDocumentRef('browser://documents/recovery/one-kept.pdf'),
            selection: [
                {pageNumber: requirePageNumber(1), languages: ['rus']},
                {pageNumber: requirePageNumber(2), languages: ['ell']},
            ],
            options: {},
            signal: new AbortController().signal,
            emit: () => undefined,
        });

        expect(outcome.kind).toBe('written');
        expect(appended).toEqual([[2]]);
        // Greek reads with its Ancient Greek sub-language; the kept Russian page needs nothing.
        expect(ensureModel.mock.calls.map(([code]) => code).sort()).toEqual(['ell', 'grc']);
    });

    it.each(['written', 'nothing-written'] as const)(
        'counts the messages recognition itself dropped when the job ends %s',
        async (ending) => {
            const text = 'This page already carries a readable text layer that OCR keeps as it is.';
            mockBrowserOcrJobPorts(async (pageNumber) =>
                ending === 'written'
                    ? fakePage(pageNumber)
                    : fakePage(pageNumber, {getTextContent: async () => ({items: [{str: text, hasEOL: false}] as never[]})}),
            );
            // Recognition's bounded collectors report three errors and two diagnostics past their bound.
            vi.doMock('@ocr-core/recognizeOcrPages', async (importOriginal) => {
                const actual = await importOriginal<typeof import('@ocr-core/recognizeOcrPages')>();
                return {
                    ...actual,
                    recognizeOcrPages: async (...args: Parameters<typeof actual.recognizeOcrPages>) => {
                        const result = await actual.recognizeOcrPages(...args);
                        result.errors.omitted += 3;
                        result.diagnostics.omitted += 2;
                        return result;
                    },
                };
            });
            const {runBrowserOcrJob} = await import('@app/platform/browser-api/browserOcrJob');

            const outcome = await runBrowserOcrJob({
                sourceRef: requireDocumentRef(`browser://documents/recovery/omitted-${ending}.pdf`),
                selection: jobPages(2),
                options: {},
                signal: new AbortController().signal,
                emit: () => undefined,
            });

            expect(outcome.kind).toBe(ending);
            expect(outcome.omittedCount).toBe(5);
        },
    );
});

describe('browser OCR model cache self-heal', () => {
    const code = 'eng';
    const pinned = new Uint8Array(OCR_LANGUAGE_MODEL_BYTES[code]);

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
        // The pinned digest is the registry's; only these bytes have it.
        vi.doMock('@app/platform/browser/browserStagedArtifact', () => ({
            sha256Hex: async (bytes: Uint8Array) =>
                bytes.byteLength === pinned.byteLength && bytes.every((byte) => byte === 0) ? OCR_LANGUAGE_MODEL_SHA256[code] : 'damaged',
        }));
        return {entries, fetchModel};
    }

    it('lets a retry repair the model while a canceled repair is still reading the cache', async () => {
        const {fetchModel} = stubModelStorage(new Uint8Array([7]), pinned);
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
        vi.stubGlobal('caches', {open: async () => cache});
        const {readCachedOcrModel} = await import('@app/platform/browser-api/browserOcrModels');
        const controller = new AbortController();
        const first = readCachedOcrModel(code, controller.signal);
        await reading.promise;
        controller.abort();
        try {
            await expect(first).rejects.toMatchObject({name: 'AbortError'});
            expect((await readCachedOcrModel(code)).byteLength).toBe(pinned.byteLength);
        } finally {
            resume.resolve();
        }
        expect((await readCachedOcrModel(code)).byteLength).toBe(pinned.byteLength);
        expect(fetchModel).toHaveBeenCalledOnce();
    });

    it('downloads a damaged cached model again once and returns the pinned bytes', async () => {
        const damaged = new Uint8Array(pinned.byteLength).fill(7);
        const {entries, fetchModel} = stubModelStorage(damaged, pinned);
        const {readCachedOcrModel} = await import('@app/platform/browser-api/browserOcrModels');

        const bytes = await readCachedOcrModel(code);

        expect(bytes.every((byte) => byte === 0)).toBe(true);
        expect(fetchModel).toHaveBeenCalledOnce();
        expect(entries.get('model')!.every((byte) => byte === 0)).toBe(true);
        // The healed entry now reads without another download.
        await readCachedOcrModel(code);
        expect(fetchModel).toHaveBeenCalledOnce();
    });

    it('fails the read when the download that heals it is not the pinned model', async () => {
        const damaged = new Uint8Array(pinned.byteLength).fill(7);
        const {entries, fetchModel} = stubModelStorage(damaged, new Uint8Array(pinned.byteLength + 1));
        const {readCachedOcrModel} = await import('@app/platform/browser-api/browserOcrModels');

        await expect(readCachedOcrModel(code)).rejects.toThrow('larger than the pinned model');
        expect(fetchModel).toHaveBeenCalledOnce();
        // The damaged entry is gone, so the next run downloads it again.
        expect(entries.has('model')).toBe(false);
    });

    it('prunes unpinned cached models on first cache open while preserving pinned entries', async () => {
        const {getOcrModelDownloadUrl} = await import('@contracts/ocrLanguages');
        const pinnedUrl = getOcrModelDownloadUrl(code);
        const staleUrl = 'https://raw.githubusercontent.com/tesseract-ocr/tessdata_best/oldref/eng.traineddata';
        const cacheStore = new Map<string, Uint8Array>([
            [pinnedUrl, pinned.slice()],
            [staleUrl, new Uint8Array([1, 2, 3])],
        ]);
        const keysFn = vi.fn(async () => [...cacheStore.keys()].map((url) => ({url}) as Request));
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
                bytes.byteLength === pinned.byteLength && bytes.every((byte) => byte === 0) ? OCR_LANGUAGE_MODEL_SHA256[code] : 'damaged',
        }));

        const {readCachedOcrModel} = await import('@app/platform/browser-api/browserOcrModels');
        const bytes = await readCachedOcrModel(code);

        expect(bytes.byteLength).toBe(pinned.byteLength);
        expect(cacheStore.has(staleUrl)).toBe(false);
        expect(cacheStore.has(pinnedUrl)).toBe(true);
        // Memoized once per JS context: a second read does not re-scan keys().
        await readCachedOcrModel(code);
        expect(keysFn).toHaveBeenCalledOnce();
    });

    it('does not fail model reads when pruning unpinned cache entries rejects', async () => {
        const {getOcrModelDownloadUrl} = await import('@contracts/ocrLanguages');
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
            const {readCachedOcrModel} = await import('@app/platform/browser-api/browserOcrModels');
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

    it('reads cropped-only authored text via whole-page catalog mode and preserves pure EVB OCR text when PDF.js has no glyphs', async () => {
        const textOptionsSeen: Array<Record<string, unknown> | undefined> = [];
        const opened: number[] = [];
        vi.doMock('@app/platform/browserDocumentStore', () => ({
            browserDocumentStore: {
                assertDocumentRevisionCurrent: async () => undefined,
                readableBlob: async () => new Blob([new Uint8Array(10)]),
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
                        evbOcrLines: [{block: 0, text: 'Pure EVB OCR survives', left: 10, right: 200, baseline: 100, size: 12}],
                    },
                ],
            })),
        }));
        vi.doMock('@app/platform/browser-api/loadBrowserPdfjsDocument', () => ({
            loadBrowserPdfjsDocument: vi.fn(async () => ({
                numPages: 2,
                getPage: async (pageNumber: number) => {
                    opened.push(pageNumber);
                    return {
                        getTextContent: async (options?: Record<string, unknown>) => {
                            textOptionsSeen.push(options);
                            return {
                                items:
                                    pageNumber === 1 && options?.textBox === 'media'
                                        ? [{str: 'CROPPED AUTHORED TEXT', dir: 'ltr', hasEOL: false}]
                                        : [],
                            };
                        },
                        cleanup: () => undefined,
                    };
                },
                loadingTask: {destroy: async () => undefined},
            })),
        }));

        const {browserOcrCapability} = await import('@app/platform/browser-api/browserOcrCapability');
        const snapshot = await browserOcrCapability.resolveDocumentTextCatalog(ref, revision);

        expect(snapshot.pageCount).toBe(2);
        expect(snapshot.pages).toEqual([
            expect.objectContaining({pageNumber: 1, text: 'CROPPED AUTHORED TEXT', source: 'pdf-native'}),
            expect.objectContaining({
                pageNumber: 2,
                text: 'Pure EVB OCR survives',
                source: 'pdf-native',
                layout: {regions: [{columns: [['Pure EVB OCR survives']], direction: 'ltr'}]},
            }),
        ]);
        // Page 2 bypassed PDF.js entirely via pure EVB visibility lines.
        expect(opened).toEqual([1]);
        expect(textOptionsSeen).toEqual([
            {
                textBox: 'media',
                applyActualText: true,
                includeAnnotationText: true,
                disableNormalization: true,
            },
        ]);
    });
});
