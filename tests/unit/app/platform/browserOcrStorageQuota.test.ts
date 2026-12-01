import {createHash} from 'node:crypto';
import {afterEach, describe, expect, it, vi} from 'vitest';
import {requireDocumentRef} from '@contracts/documentRef';
import type {IOcrCompleteResult, TOcrSearchablePdfPages} from '@contracts/electronApiOcr';
import {EARLY_PRINT_MODEL_CODES, getOcrModelDownloadUrl, type TOcrModelCode} from '@contracts/ocrLanguages';
import {requirePageNumber} from '@contracts/pageNumbers';
import {requireRequestId} from '@contracts/shared';
import type {IStorePort} from '@document-store/storePort';
import {createTesseractPassPlan} from '@ocr-core/tesseractRecipe';
import {tesseractHocr} from '@tests/helpers/tesseractHocr';

// Stand-ins for the models a job reads, so a test download is a few bytes.
const TEST_MODEL_CODES = ['eng', 'rus', 'ell', 'grc', 'heb', ...EARLY_PRINT_MODEL_CODES] as const satisfies readonly TOcrModelCode[];
const testModelBytes = (code: TOcrModelCode) => new TextEncoder().encode(code);

const STORAGE_FULL_ERRORS = [
    ['QuotaExceededError', () => new DOMException('The quota has been exceeded.', 'QuotaExceededError')],
    [
        "Firefox's NS_ERROR_DOM_QUOTA_REACHED",
        () => Object.assign(new Error('Persistent storage maximum size reached'), {name: 'NS_ERROR_DOM_QUOTA_REACHED'}),
    ],
] as const;

/** One page as Tesseract reads it: the hOCR of `words` on one line of its 100 x 100 raster. */
function tesseractPage(words: readonly string[]) {
    const hocr = tesseractHocr(100, 100, [
        {lines: [{box: [10, 10, 90, 30], words: words.map((text) => ({text, box: [10, 10, 90, 30] as const}))}]},
    ]);
    return {passes: [{stderr: '', outputs: [new TextEncoder().encode(hocr)]}]};
}

function pinModelsToTestBytes() {
    vi.doMock('@contracts/ocrLanguages', async (importOriginal) => {
        const actual = await importOriginal<typeof import('@contracts/ocrLanguages')>();
        const pinned = (read: (code: TOcrModelCode) => number | string) =>
            Object.fromEntries(TEST_MODEL_CODES.map((code) => [code, read(code)]));
        return {
            ...actual,
            OCR_LANGUAGE_MODEL_BYTES: {...actual.OCR_LANGUAGE_MODEL_BYTES, ...pinned((code) => testModelBytes(code).byteLength)},
            OCR_LANGUAGE_MODEL_SHA256: {
                ...actual.OCR_LANGUAGE_MODEL_SHA256,
                ...pinned((code) => createHash('sha256').update(testModelBytes(code)).digest('hex')),
            },
        };
    });
}

/**
 * A browser's Cache Storage for models: `cached` models are present (with
 * `cachedBytes`, the pinned bytes by default), the network serves every
 * model's pinned bytes, and `open` or `put` fail as given.
 */
function stubModelCache(
    options: {
        cached?: readonly TOcrModelCode[];
        cachedBytes?: (code: TOcrModelCode) => Uint8Array;
        openError?: () => unknown;
        putError?: () => unknown;
    } = {},
) {
    const codeByUrl = new Map(TEST_MODEL_CODES.map((code) => [getOcrModelDownloadUrl(code), code]));
    const stored = new Map(
        (options.cached ?? []).map((code) => [getOcrModelDownloadUrl(code), (options.cachedBytes ?? testModelBytes)(code)]),
    );
    const fetchModel = vi.fn(async (url: string) => new Response(testModelBytes(codeByUrl.get(url)!).slice()));
    const put = vi.fn(async (url: string, response: Response) => {
        if (options.putError) {
            throw options.putError();
        }
        stored.set(url, new Uint8Array(await response.arrayBuffer()));
    });
    vi.stubGlobal('fetch', fetchModel);
    vi.stubGlobal('Worker', function Worker() {});
    vi.stubGlobal('caches', {
        open: async () => {
            if (options.openError) {
                throw options.openError();
            }
            return {
                match: async (url: string) => {
                    const bytes = stored.get(url);
                    return bytes ? new Response(bytes.slice()) : undefined;
                },
                put,
                delete: async (url: string) => stored.delete(url),
            };
        },
    });
    return {fetchModel, put};
}

/**
 * Mocks a browser OCR job's document, page and engine ports: one page with
 * no text, the engine's reply from `runEngine`, and a durable store `port`
 * whose checkpoint memory fallback holds `maxMemoryFallbackBytes`.
 */
function mockOcrJobPorts(options: {
    runEngine?: () => Promise<unknown>;
    port?: Pick<IStorePort, 'list' | 'read' | 'writeAtomic' | 'remove'>;
    maxMemoryFallbackBytes?: number;
}) {
    vi.doMock('@app/platform/browserDocumentStore', () => ({
        browserDocumentStore: {
            stores: async () => ({durable: options.port ? {port: options.port} : null, memory: null}),
            getDocumentRevision: async () => ({token: 'drt1:browser:doc:1'}),
            readableBlob: async () => new Blob([new Uint8Array(100)]),
            stageAppend: vi.fn(async () => null),
            discardAppend: vi.fn(async () => undefined),
        },
    }));
    if (options.maxMemoryFallbackBytes !== undefined) {
        const maxMemoryFallbackBytes = options.maxMemoryFallbackBytes;
        vi.doMock('@app/platform/browser-api/browserOcrCheckpoints', async (importOriginal) => {
            const actual = await importOriginal<typeof import('@app/platform/browser-api/browserOcrCheckpoints')>();
            return {
                ...actual,
                createBrowserOcrCheckpointStore: (port: Parameters<typeof actual.createBrowserOcrCheckpointStore>[0], jobId?: string) =>
                    actual.createBrowserOcrCheckpointStore(port, jobId, {maxMemoryFallbackBytes}),
            };
        });
    }
    vi.doMock('@app/platform/browser-api/browserOcrEngineClient', () => ({
        resolveBrowserOcrLanes: () => ({lanes: 1, preprocessLanes: 0}),
        preprocessBrowserOcrRaster: vi.fn(),
        runBrowserOcrEngine: vi.fn(options.runEngine ?? (async () => tesseractPage(['ok']))),
    }));
    vi.doMock('@app/platform/browser-api/browserOcrRaster', () => ({
        BROWSER_OCR_ANNOTATION_MODE: 1,
        getBrowserOcrRasterSize: () => ({width: 100, height: 100}),
        readPageSourceDpi: () => 150,
        renderBrowserOcrRaster: vi.fn(async () => ({image: new Uint8Array([80, 54, 10, 49, 32, 49, 10, 50, 53, 53, 10, 0, 0, 0])})),
    }));
    vi.doMock('@app/platform/browser-api/browserPageOpsWorkerClient', () => ({
        runBrowserPageOpsWorkerRequest: vi.fn(async () => ({format: 'evb-pdf-ocr-text-visibility', schemaVersion: 3, pages: []})),
    }));
    vi.doMock('@app/platform/browser-api/loadBrowserPdfjsDocument', () => ({
        loadBrowserPdfjsDocument: vi.fn(async () => ({
            numPages: 1,
            getPage: vi.fn(async () => ({
                getTextContent: async () => ({items: []}),
                getViewport: () => ({width: 612, height: 792, userUnit: 1}),
                getOperatorList: async () => ({fnArray: [], argsArray: []}),
                cleanup: () => undefined,
            })),
            loadingTask: {destroy: vi.fn(async () => undefined)},
        })),
    }));
}

/** Runs English OCR over `pageNumber` (page 1 by default) through the browser capability and returns how the job ended. */
async function runEnglishOcrJob(
    requestId: string,
    selection: TOcrSearchablePdfPages = [{pageNumber: requirePageNumber(1), languages: ['eng']}],
) {
    const {browserOcrCapability} = await import('@app/platform/browser-api/browserOcrCapability');
    const completed = Promise.withResolvers<IOcrCompleteResult>();
    const stop = browserOcrCapability.onComplete((result) => completed.resolve(result));
    try {
        const started = await browserOcrCapability.createSearchablePdf(
            requireDocumentRef(`browser://documents/${requestId}/in.pdf`),
            selection,
            requireRequestId(requestId),
            {renderDpi: 150},
        );
        expect(started.started).toBe(true);
        return await completed.promise;
    } finally {
        stop();
    }
}

function expectStorageFullEnd(terminal: IOcrCompleteResult) {
    expect(terminal.success).toBe(false);
    expect(terminal.errorEnvelope).toMatchObject({
        code: 'OCR_STORAGE_QUOTA_EXCEEDED',
        message: 'OCR_STORAGE_QUOTA_EXCEEDED',
        retryable: false,
    });
}

afterEach(() => {
    vi.unstubAllGlobals();
    for (const path of [
        '@contracts/ocrLanguages',
        '@ocr-core/tesseractEngine',
        '@app/platform/browserDocumentStore',
        '@app/platform/browser-api/browserOcrCheckpoints',
        '@app/platform/browser-api/browserOcrEngineClient',
        '@app/platform/browser-api/browserOcrRaster',
        '@app/platform/browser-api/browserPageOpsWorkerClient',
        '@app/platform/browser-api/loadBrowserPdfjsDocument',
        '@app/composables/useTypedI18n',
    ]) {
        vi.doUnmock(path);
    }
    vi.resetModules();
});

describe('browser OCR admission against the document', () => {
    it('refuses a page past the end of a one-page document before preparing any model', async () => {
        pinModelsToTestBytes();
        const {fetchModel} = stubModelCache();
        mockOcrJobPorts({});

        const terminal = await runEnglishOcrJob('ocr-page-past-end', [{pageNumber: requirePageNumber(2), languages: ['eng']}]);

        expect(terminal).toMatchObject({
            success: false,
            errors: ['pages: page 2 is outside the document, which has 1 page'],
            errorEnvelope: {code: 'OCR_INVALID_PAYLOAD', retryable: false},
        });
        expect(fetchModel).not.toHaveBeenCalled();
    });

    it.each([
        {kind: 'all', pageCount: 100_000_000, languages: ['eng']},
        {kind: 'range', firstPage: 1, lastPage: 100_000_000, languages: ['eng']},
    ] satisfies TOcrSearchablePdfPages[])(
        'refuses a $kind selection of a hundred million pages against the document before listing its pages',
        async (selection) => {
            pinModelsToTestBytes();
            const {fetchModel} = stubModelCache();
            mockOcrJobPorts({});

            // Listing every page first would exhaust the heap; the document's bound refuses the selection whole.
            const terminal = await runEnglishOcrJob(`ocr-huge-${selection.kind}`, selection);

            expect(terminal).toMatchObject({
                success: false,
                errors: ['pages: page 100000000 is outside the document, which has 1 page'],
                errorEnvelope: {code: 'OCR_INVALID_PAYLOAD', retryable: false},
            });
            expect(fetchModel).not.toHaveBeenCalled();
        },
    );
});

describe('browser OCR with full site storage', () => {
    it.each(STORAGE_FULL_ERRORS)('stops at the first %s from Cache Storage instead of downloading again', async (_name, storeError) => {
        pinModelsToTestBytes();
        const {fetchModel, put} = stubModelCache({putError: storeError});
        const {ensureBrowserOcrModel} = await import('@app/platform/browser-api/browserOcrModels');

        const failure = await ensureBrowserOcrModel('eng').then(
            () => null,
            (error: unknown) => error,
        );

        expect(failure).toMatchObject({name: 'BrowserOcrModelError', retryable: false, storageFull: true});
        expect(fetchModel).toHaveBeenCalledOnce();
        expect(put).toHaveBeenCalledOnce();
    });

    it.each(STORAGE_FULL_ERRORS)('ends the job as storage full when opening the model cache throws %s', async (_name, openError) => {
        pinModelsToTestBytes();
        const {fetchModel} = stubModelCache({openError});
        mockOcrJobPorts({});

        expectStorageFullEnd(await runEnglishOcrJob('ocr-cache-open-full'));
        expect(fetchModel).not.toHaveBeenCalled();
    });

    it('ends the job with a non-retryable OCR_STORAGE_QUOTA_EXCEEDED envelope the workspace localizes', async () => {
        pinModelsToTestBytes();
        const {fetchModel} = stubModelCache({putError: () => new DOMException('The quota has been exceeded.', 'QuotaExceededError')});
        mockOcrJobPorts({});

        const terminal = await runEnglishOcrJob('ocr-full-storage');

        expectStorageFullEnd(terminal);
        expect(fetchModel).toHaveBeenCalledOnce();
        const {EN_MESSAGE_SCHEMA} = await import('@i18n-app');
        vi.doMock('@app/composables/useTypedI18n', () => ({
            useTypedI18n: () => ({
                t: (key: string) =>
                    key.split('.').reduce<unknown>((node, part) => (node as Record<string, unknown>)[part], EN_MESSAGE_SCHEMA),
            }),
        }));
        const {useOcrErrorLocalizer} = await import('@app/composables/useOcrErrorLocalizer');
        expect(useOcrErrorLocalizer().localizeOcrError(terminal, 'errors.ocr.start')).toBe(
            'Browser storage is full, so text recognition could not continue. Free space for this site and try again.',
        );
    });

    it('ends the job when an early-print model the page needs cannot be stored', async () => {
        pinModelsToTestBytes();
        const {put} = stubModelCache({
            cached: ['eng'],
            putError: () => new DOMException('The quota has been exceeded.', 'QuotaExceededError'),
        });
        // Words with the long-s signature, so the page is read again with the early-print models.
        mockOcrJobPorts({runEngine: async () => tesseractPage(Array.from({length: 10}, () => 'effeffeffe'))});

        expectStorageFullEnd(await runEnglishOcrJob('ocr-early-print-full'));
        expect(put).toHaveBeenCalled();
    });

    it('ends the job when the engine worker cannot store the model it repaired', async () => {
        pinModelsToTestBytes();
        // The cached English model is damaged; the worker downloads it again and cannot store it.
        stubModelCache({
            cached: ['eng'],
            cachedBytes: () => new TextEncoder().encode('bad'),
            putError: () => new DOMException('The quota has been exceeded.', 'QuotaExceededError'),
        });
        vi.doMock('@ocr-core/tesseractEngine', () => ({
            createTesseractEngine: (source: {loadModel: (code: TOcrModelCode) => Promise<Uint8Array>}) =>
                Object.assign(
                    async (request: {passes: Array<{models: TOcrModelCode[]}>}) => {
                        await Promise.all(request.passes.flatMap((pass) => pass.models).map((code) => source.loadModel(code)));
                        throw new Error('The engine ran without its model');
                    },
                    {getWasmMemoryBytes: () => 0},
                ),
        }));
        const workerSelf = Object.assign(new EventTarget(), {postMessage: vi.fn(), location: {href: 'http://localhost/'}});
        vi.stubGlobal('self', workerSelf);
        await import('@app/platform/browser-api/browserOcrEngine.worker');
        workerSelf.dispatchEvent(
            new MessageEvent('message', {
                data: {
                    id: 7,
                    type: 'recognize',
                    payload: {
                        image: new Uint8Array([80, 54, 10, 49, 32, 49, 10, 50, 53, 53, 10, 0, 0, 0]),
                        passes: [createTesseractPassPlan({outputBase: '/work/out', languages: ['eng'], dpi: 300})],
                    },
                },
            }),
        );
        await vi.waitFor(() => expect(workerSelf.postMessage).toHaveBeenCalledOnce());
        const reply: unknown = workerSelf.postMessage.mock.calls[0]![0];
        expect(reply).toMatchObject({id: 7, ok: false, errorEnvelope: {code: 'OCR_STORAGE_QUOTA_EXCEEDED', retryable: false}});

        // The page reads the worker's reply as the engine client settles it.
        const {settleBrowserWorkerResult} = await import('@app/platform/browser-api/settleBrowserWorkerResult');
        const engineFailure = await new Promise<Error>((resolve) => {
            settleBrowserWorkerResult(
                new Map([[7, {requestType: 'recognize', resolveData: () => true, reject: resolve}]]),
                reply,
                () => undefined,
            );
        });
        vi.unstubAllGlobals();
        stubModelCache({cached: ['eng']});
        mockOcrJobPorts({runEngine: () => Promise.reject(engineFailure)});

        expectStorageFullEnd(await runEnglishOcrJob('ocr-worker-repair-full'));
    });

    it.each(STORAGE_FULL_ERRORS)(
        'ends the job as storage full when checkpoints get %s and the memory fallback is spent',
        async (_name, storeError) => {
            pinModelsToTestBytes();
            stubModelCache({cached: ['eng']});
            const files = new Map<string, Uint8Array>();
            // The job's directory is created; every page checkpoint after it finds the store full.
            const port = {
                list: async () => [],
                read: async (path: string) => files.get(path)!,
                writeAtomic: async (path: string, bytes: Uint8Array) => {
                    if (!path.endsWith('/meta.json')) {
                        throw storeError();
                    }
                    files.set(path, bytes);
                },
                remove: async (path: string) => {
                    files.delete(path);
                },
            };
            mockOcrJobPorts({port, maxMemoryFallbackBytes: 400, runEngine: async () => tesseractPage(['x'.repeat(500)])});

            expectStorageFullEnd(await runEnglishOcrJob('ocr-checkpoint-full'));
        },
    );

    it.each(STORAGE_FULL_ERRORS)('keeps checkpoints in memory once the store reports %s', async (_name, storeError) => {
        const {createBrowserOcrCheckpointStore} = await import('@app/platform/browser-api/browserOcrCheckpoints');
        const store = await createBrowserOcrCheckpointStore(
            {
                list: async () => [],
                read: async () => new Uint8Array(),
                writeAtomic: async (path) => {
                    if (!path.endsWith('/meta.json')) {
                        throw storeError();
                    }
                },
                remove: async () => undefined,
            },
            'quota-to-memory',
        );
        try {
            await store.stagePage({pageNumber: 1, layer: {rasterWidthPx: 10, rasterHeightPx: 10, blocks: []}, diagnostics: []});
            expect(store.getPageCount()).toBe(1);
        } finally {
            await store.cleanup();
        }
    });

    it('prepares the full 4-language closure (including ell -> grc) and maps Safari/Cache Storage QuotaExceededError to non-retryable OCR_STORAGE_QUOTA_EXCEEDED', async () => {
        pinModelsToTestBytes();
        const quotaUrl = getOcrModelDownloadUrl('grc');
        const requestedUrls: string[] = [];
        const cached = new Set<string>();
        const fetchModel = vi.fn(async (url: string) => {
            requestedUrls.push(url);
            const code = TEST_MODEL_CODES.find((candidate) => getOcrModelDownloadUrl(candidate) === url)!;
            return new Response(testModelBytes(code).slice());
        });
        const put = vi.fn(async (url: string) => {
            if (url === quotaUrl) {
                throw new DOMException('The quota has been exceeded.', 'QuotaExceededError');
            }
            cached.add(url);
        });
        vi.stubGlobal('fetch', fetchModel);
        vi.stubGlobal('Worker', function Worker() {});
        vi.stubGlobal('caches', {
            open: async () => ({
                match: async (url: string) => {
                    if (!cached.has(url)) {
                        return undefined;
                    }
                    const code = TEST_MODEL_CODES.find((candidate) => getOcrModelDownloadUrl(candidate) === url)!;
                    return new Response(testModelBytes(code).slice());
                },
                put,
                delete: async (url: string) => cached.delete(url),
            }),
        });
        const runEngine = vi.fn(async () => tesseractPage(['ok']));
        mockOcrJobPorts({runEngine});

        const terminal = await runEnglishOcrJob('ocr-4lang-quota', [
            {pageNumber: requirePageNumber(1), languages: ['eng', 'rus', 'ell', 'heb']},
        ]);

        expectStorageFullEnd(terminal);
        // The sub-language `grc` (from `ell`) was attempted as part of the 4-language closure and never retried on QuotaExceededError.
        expect(requestedUrls.filter((url) => url === quotaUrl)).toHaveLength(1);
        expect(runEngine).not.toHaveBeenCalled();
    });
});
