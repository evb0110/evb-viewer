import {afterEach, beforeAll, beforeEach, describe, expect, it, onTestFinished, vi} from 'vitest';
import {requireDocumentRef} from '@contracts/documentRef';
import {requireRequestId} from '@contracts/shared';
import {requirePageNumber} from '@contracts/pageNumbers';
import {createScanCleanupPageOverride} from '@contracts/scan-cleanup/scanCleanupPageOverrides';
import type {
    IScanCleanupDetectionResult,
    IScanCleanupPreviewRequest,
    TScanCleanupDetectionJobState,
    TScanCleanupJobState,
    TScanCleanupPreviewWireResult,
} from '@contracts/scan-cleanup/electronApiScanCleanup';
import type {
    IBrowserScanCleanupPreviewBase,
    IBrowserScanCleanupPreviewRendering,
    IRenderBrowserScanCleanupPreviewInput,
} from '@app/platform/browser-api/browserScanCleanupJob';
import {cast} from '@tests/helpers/cast';
import {isRecord} from '@contracts/runtimeGuards';
import type {IOcrSearchablePdfOptions, TOcrSearchablePdfPages} from '@contracts/electronApiOcr';
import {createTesseractPassPlan} from '@ocr-core/tesseractRecipe';
import type {IOcrRecognizedPage} from '@ocr-core/recognizeOcrPages';
import {decodeOcrStructuredPageLayer, OCR_STRUCTURED_PAGE_LAYER_MAX_BYTES} from '@contracts/ocrStructuredPageLayer';
import {sha256Hex} from '@app/platform/browser/browserStagedArtifact';
import {tesseractHocr} from '@tests/helpers/tesseractHocr';

const browserPlatformWiringTimeoutMs = 8_000;

/** A recognized page holding one word, as recognition hands it to the checkpoint store. */
function recognizedPage(pageNumber: number, word = `word${pageNumber}`): IOcrRecognizedPage {
    return {
        pageNumber,
        layer: {
            rasterWidthPx: 100,
            rasterHeightPx: 100,
            blocks: [
                {
                    lines: [
                        {
                            bbox: [10, 10, 30, 22],
                            direction: 'ltr',
                            words: [{text: word, bbox: [10, 10, 30, 22], direction: 'ltr', spaceAfter: false}],
                        },
                    ],
                },
            ],
        },
        diagnostics: [],
    };
}

/** The hOCR a pass returns for a page whose one word, `text`, sits in its top-left 10 x 10 pixels. */
function engineHocr(text: string, count = 1) {
    return new TextEncoder().encode(
        tesseractHocr(10, 10, [
            {lines: [{box: [1, 1, 9, 9], words: Array.from({length: count}, () => ({text, box: [1, 1, 9, 9] as const}))}]},
        ]),
    );
}

/** The word a chunk's serialized page layer holds. */
function layerWord(bytes: Uint8Array) {
    return decodeOcrStructuredPageLayer(bytes)!.blocks[0]!.lines[0]!.words[0]!.text;
}

describe('browser OCR capability', {timeout: 20_000}, () => {
    beforeAll(async () => {
        // The first import transforms the whole browser platform, which takes
        // seconds on a loaded machine. Pay that once here so the wiring budget
        // below measures the wiring, not the transform.
        const consoleError = vi.spyOn(console, 'error').mockImplementation(() => undefined);
        try {
            await import('@app/platform/browserPlatformApi');
        } finally {
            consoleError.mockRestore();
        }
    });

    it('closes every raster tile when allocating the assembled PPM fails', async () => {
        const {assembleBrowserPdfRasterPpm} = await import('@app/platform/browser-api/assembleBrowserPdfRasterPpm');
        const states = [{closed: false}, {closed: false}];
        const tiles = states.map((state) =>
            cast<ImageBitmap>({
                width: 1,
                height: 1,
                close() {
                    state.closed = true;
                },
            }),
        );
        vi.stubGlobal(
            'OffscreenCanvas',
            class {
                public width = 1;
                public height = 1;
            },
        );
        try {
            expect(() =>
                assembleBrowserPdfRasterPpm({
                    width: Number.MAX_SAFE_INTEGER,
                    height: 2,
                    tiles,
                }),
            ).toThrow(RangeError);
            expect(states.map((state) => state.closed)).toEqual([true, true]);
        } finally {
            vi.unstubAllGlobals();
        }
    });

    it('refuses OCR with its reason when the browser cannot run the engine', async () => {
        vi.stubGlobal('Worker', undefined);
        try {
            const {browserOcrCapability} = await import('@app/platform/browser-api/browserOcrCapability');

            await expect(browserOcrCapability.getLanguages()).resolves.toEqual([]);
            await expect(
                browserOcrCapability.createSearchablePdf(
                    requireDocumentRef('browser://documents/a/in.pdf'),
                    [
                        {
                            pageNumber: requirePageNumber(1),
                            languages: ['eng'],
                        },
                    ],
                    requireRequestId('request-2'),
                ),
            ).resolves.toMatchObject({
                started: false,
                errorEnvelope: {
                    code: 'OCR_BROWSER_UNSUPPORTED',
                    message: 'OCR_BROWSER_UNSUPPORTED',
                },
            });
        } finally {
            vi.unstubAllGlobals();
        }
    });

    describe('in a browser that can run the engine', () => {
        beforeEach(() => {
            vi.stubGlobal('Worker', function Worker() {});
            vi.stubGlobal('caches', {open: () => Promise.resolve({match: () => Promise.resolve(undefined)})});
        });
        afterEach(() => {
            vi.unstubAllGlobals();
        });

        it('offers every desktop language, each still to download', async () => {
            const {browserOcrCapability} = await import('@app/platform/browser-api/browserOcrCapability');
            const {AVAILABLE_OCR_LANGUAGES} = await import('@contracts/ocrLanguages');

            const languages = await browserOcrCapability.getLanguages();
            expect(languages.map((language) => language.code)).toEqual(AVAILABLE_OCR_LANGUAGES.map((language) => language.code));
            expect(new Set(languages.map((language) => language.modelState))).toEqual(new Set(['missing']));
        });

        it('refuses a language outside the registry', async () => {
            const {browserOcrCapability} = await import('@app/platform/browser-api/browserOcrCapability');

            await expect(
                browserOcrCapability.createSearchablePdf(
                    requireDocumentRef('browser://documents/a/in.pdf'),
                    [
                        {
                            pageNumber: requirePageNumber(1),
                            languages: ['xyz'],
                        },
                    ],
                    requireRequestId('request-3'),
                ),
            ).resolves.toMatchObject({
                started: false,
                error: 'Unsupported OCR language: xyz',
                errorEnvelope: {code: 'OCR_INVALID_PAYLOAD'},
            });
        });
    });

    it('reports unknown jobs and results without touching documents', async () => {
        const {browserOcrCapability} = await import('@app/platform/browser-api/browserOcrCapability');

        await expect(browserOcrCapability.cancel(requireRequestId('request-5'))).resolves.toEqual({
            canceled: false,
            reason: 'not-found',
        });
        await expect(
            browserOcrCapability.acknowledgeResultFile(
                requireRequestId('request-5'),
                requireDocumentRef('browser://documents/b/result.pdf'),
            ),
        ).resolves.toEqual({cleaned: false});
    });

    it(
        'wires the browser platform to the browser OCR capability lazily',
        async () => {
            vi.spyOn(console, 'error').mockImplementation(() => undefined);
            vi.stubGlobal('Worker', function Worker() {});
            vi.stubGlobal('caches', {open: () => Promise.resolve({match: () => Promise.resolve(undefined)})});
            try {
                const {browserPlatformApi} = await import('@app/platform/browserPlatformApi');
                const {browserOcrCapability} = await import('@app/platform/browser-api/browserOcrCapability');

                await expect(browserPlatformApi.ocr.getLanguages()).resolves.toEqual(await browserOcrCapability.getLanguages());
                await expect(browserPlatformApi.ocr.cancel(requireRequestId('request-wired-1'))).resolves.toEqual({
                    canceled: false,
                    reason: 'not-found',
                });
            } finally {
                vi.unstubAllGlobals();
            }
        },
        browserPlatformWiringTimeoutMs,
    );
});

describe('OCR request validation parity across desktop, browser and the assistant', () => {
    beforeEach(() => {
        vi.resetModules();
        vi.stubGlobal('Worker', function Worker() {});
        vi.stubGlobal('caches', {open: () => Promise.resolve({match: () => Promise.resolve(undefined)})});
    });
    afterEach(() => {
        vi.doUnmock('@app/platform/browser-api/browserOcrJob');
        vi.unstubAllGlobals();
        vi.resetModules();
    });

    async function loadEntryPoints() {
        const recognized: Array<{selection: unknown; options: unknown}> = [];
        vi.doMock('@app/platform/browser-api/browserOcrJob', () => ({
            runBrowserOcrJob: vi.fn(async (input: {selection: unknown; options: unknown}) => {
                recognized.push({selection: input.selection, options: input.options});
                return {kind: 'nothing-written', targeted: false, errors: [], diagnostics: []};
            }),
        }));
        const {browserOcrCapability} = await import('@app/platform/browser-api/browserOcrCapability');
        const {validateCreateSearchablePdfPayload} = await import('@electron/features/ocr/contracts');
        const {OCR_PLATFORM_FEATURE} = await import('@contracts/ocrPlatformFeature');
        const {parseAgentOcrRunOptions} = await import('@contracts/agentOcr');
        const {validateMcpToolArguments} = await import('@electron/features/agent/mcp/mcpToolDefinitions');
        // The decoder the desktop registrar runs on every ocr:createSearchablePdf invoke.
        const decodeIpcArgs = OCR_PLATFORM_FEATURE.ipcCodecs[OCR_PLATFORM_FEATURE.invokeChannels.createSearchablePdf]!.decodeArgs;
        let requestNumber = 0;
        return {
            recognized,
            desktop(pages: unknown, options?: unknown) {
                try {
                    const [sourcePdfPath, decodedPages, requestId, decodedOptions] = decodeIpcArgs(
                        options === undefined
                            ? ['/tmp/source.pdf', pages, 'parity-request']
                            : ['/tmp/source.pdf', pages, 'parity-request', options],
                    );
                    return validateCreateSearchablePdfPayload(sourcePdfPath, decodedPages, requestId, decodedOptions);
                } catch (error) {
                    return (error as Error).message;
                }
            },
            /** The assistant's MCP call, as the advertised schema checks it; its reason follows the field path. */
            mcp(input: unknown) {
                try {
                    const validated: unknown = validateMcpToolArguments('evb_run_action', {id: 'ocr.start', input});
                    return isRecord(validated) ? validated.input : validated;
                } catch (error) {
                    return (error as Error).message;
                }
            },
            async browser(pages: unknown, options?: unknown) {
                requestNumber += 1;
                const started = await browserOcrCapability.createSearchablePdf(
                    requireDocumentRef(`browser://documents/parity-${requestNumber}/in.pdf`),
                    cast<TOcrSearchablePdfPages>(pages),
                    requireRequestId(`parity-${requestNumber}`),
                    cast<IOcrSearchablePdfOptions>(options),
                );
                return started.started ? started : started.error;
            },
            agent(options: unknown) {
                try {
                    return parseAgentOcrRunOptions(options);
                } catch (error) {
                    return (error as Error).message;
                }
            },
        };
    }

    it.each([
        {languages: ['hebx'], reason: 'Unsupported OCR language: hebx'},
        {languages: ['hebx', 'eng'], reason: 'Unsupported OCR language: hebx'},
        {languages: ['eng', 'fra', 'deu', 'spa', 'ita'], reason: 'OCR recognition accepts at most 4 languages per request'},
        {languages: [' eng '], reason: 'Unsupported OCR language:  eng '},
        {languages: ['eng', 'eng'], reason: 'Duplicate OCR language: eng'},
        {languages: [], reason: 'Choose an OCR language to recognize'},
    ])('refuses languages $languages everywhere: $reason', async ({languages, reason}) => {
        const entry = await loadEntryPoints();
        const selection = {kind: 'all', pageCount: 2, languages};
        expect(entry.desktop(selection)).toBe(reason);
        await expect(entry.browser(selection)).resolves.toBe(reason);
        expect(entry.agent({languages})).toBe(reason);
        expect(entry.mcp({languages})).toBe(`evb_run_action arguments did not match its advertised schema: /languages ${reason}`);
        expect(entry.recognized).toEqual([]);
    });

    it('accepts 1 to 4 exact registry languages in Primary-first order everywhere', async () => {
        const entry = await loadEntryPoints();
        for (const languages of [['eng'], ['heb', 'eng', 'ell', 'rus']]) {
            const selection = {kind: 'all', pageCount: 2, languages};
            expect(entry.desktop(selection)).toMatchObject({pages: selection});
            await expect(entry.browser(selection)).resolves.toMatchObject({started: true});
            expect(entry.agent({languages})).toEqual({languages});
            expect(entry.mcp({languages})).toEqual({languages});
        }
    });

    it('rounds a fractional render DPI and reads a bare page list identically on desktop and in the browser', async () => {
        const entry = await loadEntryPoints();
        const pages = [{pageNumber: 2, languages: ['eng']}];
        for (const options of [{renderDpi: 299.6}, 299.6]) {
            expect(entry.desktop({pages}, options)).toMatchObject({pages, options: {renderDpi: 300}});
            await expect(entry.browser({pages}, options)).resolves.toMatchObject({started: true});
        }
        await vi.waitFor(() => expect(entry.recognized).toHaveLength(2));
        expect(entry.recognized).toEqual([
            {selection: pages, options: {renderDpi: 300}},
            {selection: pages, options: {renderDpi: 300}},
        ]);
    });

    it('refuses duplicate explicit pages and orders the rest ascending everywhere, before any job starts', async () => {
        const entry = await loadEntryPoints();
        const duplicates = [
            {pageNumber: 1, languages: ['eng']},
            {pageNumber: 1, languages: ['eng']},
        ];
        expect(entry.desktop(duplicates)).toBe('pages lists page 1 more than once');
        await expect(entry.browser(duplicates)).resolves.toBe('pages lists page 1 more than once');
        expect(entry.desktop({kind: 'pages', pages: duplicates})).toBe('pages.pages lists page 1 more than once');
        await expect(entry.browser({kind: 'pages', pages: duplicates})).resolves.toBe('pages.pages lists page 1 more than once');
        expect(entry.recognized).toEqual([]);

        const unordered = [
            {pageNumber: 3, languages: ['eng']},
            {pageNumber: 1, languages: ['eng']},
        ];
        const ordered = [unordered[1], unordered[0]];
        expect(entry.desktop(unordered)).toMatchObject({pages: ordered});
        await expect(entry.browser(unordered)).resolves.toMatchObject({started: true});
        await vi.waitFor(() => expect(entry.recognized).toHaveLength(1));
        expect(entry.recognized[0]?.selection).toEqual(ordered);
    });

    it('reads only options the request itself carries, and refuses a non-boolean acknowledgement everywhere', async () => {
        const entry = await loadEntryPoints();
        const selection = {kind: 'all', pageCount: 1, languages: ['eng']};
        const inherited: unknown = Object.create({supersessionPolicy: 'replace-all', replaceAllAcknowledged: true, renderDpi: 600});
        expect(entry.desktop(selection, inherited)).toMatchObject({options: {}});
        await expect(entry.browser(selection, inherited)).resolves.toMatchObject({started: true});
        await vi.waitFor(() => expect(entry.recognized).toHaveLength(1));
        expect(entry.recognized[0]?.options).toEqual({});

        for (const supersessionPolicy of ['replace-evb', 'replace-all']) {
            const options = {supersessionPolicy, replaceAllAcknowledged: 'yes'};
            expect(entry.desktop(selection, options)).toBe('ocrOptions.replaceAllAcknowledged must be a boolean');
            await expect(entry.browser(selection, options)).resolves.toBe('ocrOptions.replaceAllAcknowledged must be a boolean');
            expect(entry.agent(options)).toBe('replaceAllAcknowledged must be a boolean');
            expect(entry.mcp(options)).toBe(
                'evb_run_action arguments did not match its advertised schema: /replaceAllAcknowledged replaceAllAcknowledged must be a boolean',
            );
        }
        expect(entry.recognized).toHaveLength(1);
    });

    it('refuses pages that together ask for more than 4 languages across one request', async () => {
        const entry = await loadEntryPoints();
        const validFourAcrossPages = [
            {pageNumber: 1, languages: ['eng', 'rus']},
            {pageNumber: 2, languages: ['ell', 'heb']},
        ];
        expect(entry.desktop(validFourAcrossPages)).toMatchObject({pages: validFourAcrossPages});
        await expect(entry.browser(validFourAcrossPages)).resolves.toMatchObject({started: true});

        const pages = [
            {pageNumber: 1, languages: ['eng', 'rus']},
            {pageNumber: 2, languages: ['ell', 'heb']},
            {pageNumber: 3, languages: ['fra']},
        ];
        const reason = 'OCR recognition accepts at most 4 languages per request';
        expect(entry.desktop(pages)).toBe(reason);
        await expect(entry.browser(pages)).resolves.toBe(reason);
    });

    it('refuses unsupported page segmentation and unacknowledged replace-all everywhere', async () => {
        const {UNSUPPORTED_PAGE_SEGMENTATION_MODE_PROBLEM} = await import('@contracts/agentOcr');
        const {OCR_REPLACE_ALL_UNACKNOWLEDGED_PROBLEM} = await import('@contracts/electronApiOcr');
        const entry = await loadEntryPoints();
        const selection = {kind: 'all', pageCount: 1, languages: ['eng']};
        for (const pageSegmentationMode of [0, 2, 12, 14]) {
            expect(entry.desktop(selection, {pageSegmentationMode})).toContain(UNSUPPORTED_PAGE_SEGMENTATION_MODE_PROBLEM);
            await expect(entry.browser(selection, {pageSegmentationMode})).resolves.toContain(UNSUPPORTED_PAGE_SEGMENTATION_MODE_PROBLEM);
            expect(entry.agent({pageSegmentationMode})).toContain(UNSUPPORTED_PAGE_SEGMENTATION_MODE_PROBLEM);
            expect(entry.mcp({pageSegmentationMode})).toContain(UNSUPPORTED_PAGE_SEGMENTATION_MODE_PROBLEM);
        }
        // The assistant's advertised schema has no null mode, and its parser agrees.
        expect(entry.agent({pageSegmentationMode: null})).toContain(UNSUPPORTED_PAGE_SEGMENTATION_MODE_PROBLEM);
        expect(entry.mcp({pageSegmentationMode: null})).toContain(UNSUPPORTED_PAGE_SEGMENTATION_MODE_PROBLEM);
        for (const options of [{supersessionPolicy: 'replace-all'}, {supersessionPolicy: 'replace-all', replaceAllAcknowledged: false}]) {
            expect(entry.desktop(selection, options)).toBe(OCR_REPLACE_ALL_UNACKNOWLEDGED_PROBLEM);
            await expect(entry.browser(selection, options)).resolves.toBe(OCR_REPLACE_ALL_UNACKNOWLEDGED_PROBLEM);
            expect(entry.agent(options)).toBe(OCR_REPLACE_ALL_UNACKNOWLEDGED_PROBLEM);
            expect(entry.mcp(options)).toBe(
                `evb_run_action arguments did not match its advertised schema: / ${OCR_REPLACE_ALL_UNACKNOWLEDGED_PROBLEM}`,
            );
        }
        expect(entry.recognized).toEqual([]);
    });

    it('merges overlapping page ranges and keeps acknowledged options identically on desktop and in the browser', async () => {
        const entry = await loadEntryPoints();
        const selection = {
            kind: 'ranges',
            ranges: [
                {firstPage: 5, lastPage: 6},
                {firstPage: 1, lastPage: 3},
                {firstPage: 2, lastPage: 4},
                {firstPage: 9, lastPage: 9},
            ],
            languages: ['eng'],
        };
        const options = {pageSegmentationMode: 6, supersessionPolicy: 'replace-all', replaceAllAcknowledged: true};
        expect(entry.desktop(selection, options)).toMatchObject({
            pages: {
                kind: 'ranges',
                ranges: [
                    {firstPage: 1, lastPage: 6},
                    {firstPage: 9, lastPage: 9},
                ],
                languages: ['eng'],
            },
            options,
        });
        await expect(entry.browser(selection, options)).resolves.toMatchObject({started: true});
        await vi.waitFor(() => expect(entry.recognized).toHaveLength(1));
        expect(entry.recognized[0]).toEqual({
            selection: {
                kind: 'ranges',
                ranges: [
                    {firstPage: 1, lastPage: 6},
                    {firstPage: 9, lastPage: 9},
                ],
                languages: ['eng'],
            },
            options,
        });
        expect(entry.agent({languages: ['eng'], ...options})).toEqual({languages: ['eng'], ...options});
        expect(entry.mcp({languages: ['eng'], ...options})).toEqual({languages: ['eng'], ...options});
    });
});

interface IPendingRender {
    input: IRenderBrowserScanCleanupPreviewInput;
    resolve: (rendering: IBrowserScanCleanupPreviewRendering) => void;
}

const renders = {pending: [] as IPendingRender[]};
const destroyed = {count: 0};

/** The source boundary and the job's renders, settled by each test. */
function mockScanCleanupPreviewSource() {
    vi.doMock('@app/platform/browser-api/browserScanCleanupJob', () => ({
        renderBrowserScanCleanupWorkspacePreview: (input: IRenderBrowserScanCleanupPreviewInput) =>
            new Promise<IBrowserScanCleanupPreviewRendering>((resolve, reject) => {
                input.signal.addEventListener('abort', () => reject(new DOMException('Aborted', 'AbortError')), {once: true});
                renders.pending.push({
                    input,
                    resolve,
                });
            }),
    }));
    vi.doMock('@app/platform/browserDocumentStore', () => ({
        getBrowserDocumentFileName: () => 'scan.pdf',
        browserDocumentStore: {
            assertDocumentRevisionCurrent: vi.fn(async () => undefined),
            read: vi.fn(async () => new Uint8Array([1, 2, 3])),
            readableBlob: vi.fn(async () => new Blob([new Uint8Array([1, 2, 3])])),
            readableRevision: vi.fn(async (_ref: string, expected?: {token?: string}) => ({
                blob: new Blob([new Uint8Array([1, 2, 3])]),
                token: expected?.token ?? 'revision-1',
                byteRevision: 1,
                instance: Symbol('scan-preview-source'),
            })),
        },
    }));
    vi.doMock('@app/platform/browser-api/browserPageOpsWorkerClient', () => ({
        evictBrowserPageOpsDocumentCache: vi.fn(),
        runBrowserPageOpsWorkerRequest: vi.fn(async () => ({
            pageCount: 2,
            pages: [1, 2].map((pageNumber) => ({
                pageNumber,
                xPoints: 0,
                yPoints: 0,
                widthPoints: 612,
                heightPoints: 792,
                rotation: 0,
                rasterUses: [],
                rasterInventoryComplete: true,
                hasAnnotations: false,
            })),
        })),
    }));
    vi.doMock('@app/platform/browser-api/loadBrowserPdfjsDocument', () => ({
        loadBrowserPdfjsDocument: vi.fn(async () => ({
            numPages: 2,
            loadingTask: {
                destroy: vi.fn(async () => {
                    destroyed.count += 1;
                }),
            },
        })),
    }));
}

const scanCleanupPreviewOptions = {
    preserveOriginalQuality: false,
    layoutMode: 'auto',
    outputMode: 'auto',
    thickness: 0,
    crop: true,
    matchPageSize: true,
    pageAlignment: 'ink',
    marginsMm: {
        leftMm: 5,
        topMm: 5,
        rightMm: 5,
        bottomMm: 5,
    },
    readingOrder: 'ltr',
    skipBlankPages: false,
    pageOverrides: {},
} satisfies IScanCleanupPreviewRequest['options'];

let nextRequest = 0;
function request(overrides: Partial<IScanCleanupPreviewRequest> = {}): IScanCleanupPreviewRequest {
    nextRequest += 1;
    return {
        requestId: requireRequestId(`preview-${String(nextRequest)}`),
        sourcePdfPath: requireDocumentRef('/docs/scan.pdf'),
        ownerId: 'owner-1',
        documentRevision: 'revision-1',
        pageNumber: requirePageNumber(1),
        options: scanCleanupPreviewOptions,
        visible: true,
        ...overrides,
    };
}

function rendering(pageNumber: number, base: IBrowserScanCleanupPreviewBase | null = null): IBrowserScanCleanupPreviewRendering {
    return {
        result: {
            pageNumber: requirePageNumber(pageNumber),
            totalPages: 2,
            rawWidthPx: 100,
            rawHeightPx: 100,
            pageMetadata: {} as never,
            outputs: [],
        },
        base,
    };
}

const retainedBase = cast<IBrowserScanCleanupPreviewBase>({pageSize: {pageNumber: 1}, outputMode: 'bw'});
const halfViewport = {full: {xNormalized: 0, yNormalized: 0, widthNormalized: 0.5, heightNormalized: 0.5, rotationDegrees: 0 as const}};

function basePreviewIdOf(result: TScanCleanupPreviewWireResult) {
    return result.canceled === true ? undefined : result.basePreviewId;
}

async function settleTurns() {
    for (let turn = 0; turn < 10; turn += 1) {
        await Promise.resolve();
    }
}

describe('browser scan cleanup preview admission', () => {
    beforeEach(() => {
        vi.resetModules();
        renders.pending = [];
        destroyed.count = 0;
        mockScanCleanupPreviewSource();
    });

    afterEach(() => {
        for (const path of [
            '@app/platform/browser-api/browserScanCleanupJob',
            '@app/platform/browserDocumentStore',
            '@app/platform/browser-api/browserPageOpsWorkerClient',
            '@app/platform/browser-api/loadBrowserPdfjsDocument',
        ]) {
            vi.doUnmock(path);
        }
    });

    async function loadCapability() {
        return (await import('@app/platform/browser-api/browserScanCleanupCapability')).browserScanCleanupCapability;
    }

    it.each([
        {job: 'detection', retire: false},
        {job: 'conversion', retire: false},
        {job: 'detection', retire: true},
        {job: 'conversion', retire: true},
    ] as const)('answers a late browser $job subscriber with the terminal state or retirement (retire=$retire)', async ({job, retire}) => {
        const capability = await loadCapability();
        const {browserDocumentStore} = await import('@app/platform/browserDocumentStore');
        const failure = 'Fixture source went away';
        vi.mocked(browserDocumentStore.assertDocumentRevisionCurrent).mockRejectedValue(new Error(failure));
        const input = request();
        const detection = job === 'detection';
        const terminal = Promise.withResolvers<TScanCleanupDetectionJobState | TScanCleanupJobState>();
        const events: unknown[] = [];
        const listen = detection ? capability.onDetectionJobState : capability.onJobState;
        const subscribe = detection ? capability.subscribeDetectionJob : capability.subscribeJob;
        vi.useFakeTimers({toFake: ['setTimeout', 'clearTimeout', 'Date']});
        const stop = listen((state) => {
            events.push(state);
            if (state.status === 'failed' || state.status === 'completed' || state.status === 'canceled') {
                terminal.resolve(state);
            }
        });
        try {
            const started = await (detection ? capability.detectAll(input) : capability.start(input));
            expect(started.started).toBe(true);
            const expected = {jobId: started.jobId, status: 'failed', error: failure};
            await expect(terminal.promise).resolves.toMatchObject(expected);
            await expect(subscribe(started.jobId, input)).resolves.toMatchObject(expected);
            const reconnect = detection ? capability.subscribeDetectionJob : capability.reconnectJob;
            await expect(reconnect(started.jobId, input)).resolves.toMatchObject(expected);
            if (retire) {
                // Move only the owner's retention clock. Arrival of the
                // retirement event should require no renderer state read.
                await vi.advanceTimersByTimeAsync(60_000);
                expect(events).toContainEqual(
                    expect.objectContaining({
                        jobId: started.jobId,
                        status: 'retired',
                    }),
                );
            }
        } finally {
            stop();
            vi.useRealTimers();
        }
    });

    it('leaves no PDF source open when the working copy closes before a preview is admitted', async () => {
        const capability = await loadCapability();
        const {closeBrowserWorkingCopyWork} = await import('@app/platform/browser-api/browserWorkingCopyClose');
        const loadPdf = vi.mocked((await import('@app/platform/browser-api/loadBrowserPdfjsDocument')).loadBrowserPdfjsDocument);

        const preview = capability.preview(request());
        const close = closeBrowserWorkingCopyWork(requireDocumentRef('/docs/scan.pdf'));
        await expect(preview).resolves.toEqual({canceled: true});
        await close;
        await settleTurns();

        expect(renders.pending).toHaveLength(0);
        expect(destroyed.count).toBe(loadPdf.mock.calls.length);
    });

    it('declines a speculative neighbour without retiring the visible page', async () => {
        const capability = await loadCapability();
        const visible = capability.preview(request());
        await vi.waitFor(() => expect(renders.pending).toHaveLength(1));

        await expect(
            capability.preview(
                request({
                    visible: false,
                    pageNumber: requirePageNumber(2),
                }),
            ),
        ).resolves.toEqual({canceled: true});

        renders.pending[0]!.resolve(rendering(1));
        await expect(visible).resolves.toMatchObject({pageNumber: 1});
        expect(renders.pending).toHaveLength(1);
    });

    it('refines the retained base its id names, replaying the request that base was planned from', async () => {
        const capability = await loadCapability();
        const basePreview = capability.preview(request());
        await vi.waitFor(() => expect(renders.pending).toHaveLength(1));
        renders.pending[0]!.resolve(rendering(1, retainedBase));
        const basePreviewId = basePreviewIdOf(await basePreview);
        expect(basePreviewId).toEqual(expect.any(String));

        const viewport = {basePreviewId: basePreviewId!, viewports: halfViewport, outputMode: 'bw' as const};
        const detailRequest = request({visible: false, options: {...scanCleanupPreviewOptions, thickness: 2}, detail: viewport});
        const detail = capability.preview(detailRequest);
        await vi.waitFor(() => expect(renders.pending).toHaveLength(2));
        expect(renders.pending[1]!.input.base).toBe(retainedBase);
        // Options that changed since the base do not reach the detail.
        expect(renders.pending[1]!.input.request).toEqual({
            ...renders.pending[0]!.input.request,
            requestId: detailRequest.requestId,
            detail: viewport,
        });
        renders.pending[1]!.resolve(rendering(1));
        const detailResult = await detail;
        expect(detailResult).toMatchObject({pageNumber: 1, requestId: detailRequest.requestId});
        expect(basePreviewIdOf(detailResult)).toBeUndefined();
    });

    it('shares one render between two requests for the same picture', async () => {
        const capability = await loadCapability();
        const first = capability.preview(request());
        await vi.waitFor(() => expect(renders.pending).toHaveLength(1));
        const second = capability.preview(request());
        await settleTurns();
        expect(renders.pending).toHaveLength(1);
        renders.pending[0]!.resolve(rendering(1));
        const [firstResult, secondResult] = await Promise.all([first, second]);
        expect(firstResult).toMatchObject({pageNumber: 1});
        expect(secondResult).toMatchObject({pageNumber: 1});
        expect('requestId' in firstResult && 'requestId' in secondResult && firstResult.requestId !== secondResult.requestId).toBe(true);
    });

    it('renders a visible page once when navigation retains and reschedules it', async () => {
        const capability = await loadCapability();
        const visible = request();
        const first = capability.preview(visible);
        await vi.waitFor(() => expect(renders.pending).toHaveLength(1));

        const navigation = {
            sourcePdfPath: visible.sourcePdfPath,
            ownerId: visible.ownerId,
            documentRevision: visible.documentRevision,
            retainPages: [visible.pageNumber],
            invalidateRawCache: false,
        };
        const retired = await capability.cancelPreview(navigation);
        const replacement = request();
        const second = capability.preview(replacement);
        try {
            // Queue behind the replacement's admission before releasing the
            // engine. This cancellation is for an unrelated owner.
            await capability.cancelPreview({...navigation, ownerId: 'other-owner'});
            if (retired) {
                await vi.waitFor(() => expect(renders.pending).toHaveLength(2));
            }
            for (const render of renders.pending) {
                render.resolve(rendering(1));
            }
            const results = await Promise.all([first, second]);
            expect(renders.pending.map((render) => render.input.request.pageNumber)).toEqual([visible.pageNumber]);
            expect(results).toMatchObject([
                {pageNumber: visible.pageNumber, requestId: visible.requestId},
                {pageNumber: visible.pageNumber, requestId: replacement.requestId},
            ]);
        } finally {
            await capability.cancelPreview({
                ...navigation,
                retainPages: [],
                invalidateRawCache: true,
            });
            await Promise.allSettled([first, second]);
        }
    });

    it('retires a base for another page and answers it canceled', async () => {
        const capability = await loadCapability();
        const first = capability.preview(request());
        await vi.waitFor(() => expect(renders.pending).toHaveLength(1));
        const second = capability.preview(request({pageNumber: requirePageNumber(2)}));
        await expect(first).resolves.toEqual({canceled: true});
        await vi.waitFor(() => expect(renders.pending).toHaveLength(2));
        renders.pending[1]!.resolve(rendering(2));
        await expect(second).resolves.toMatchObject({pageNumber: 2});
    });

    it('answers a detail whose base handle is unknown, replaced or of another mode as a stale base', async () => {
        const capability = await loadCapability();
        const detailOf = (basePreviewId: string, outputMode: 'bw' | 'color' | 'mixed') =>
            capability.preview(request({visible: false, detail: {basePreviewId, viewports: halfViewport, outputMode}}));
        const staleBase = {canceled: true, staleBase: true};
        await expect(detailOf('never-rendered', 'bw')).resolves.toEqual(staleBase);

        const first = capability.preview(request());
        await vi.waitFor(() => expect(renders.pending).toHaveLength(1));
        renders.pending[0]!.resolve(rendering(1, retainedBase));
        const firstId = basePreviewIdOf(await first)!;
        await expect(detailOf(firstId, 'color')).resolves.toEqual(staleBase);
        await expect(
            capability.preview(
                request({
                    pageNumber: requirePageNumber(2),
                    visible: false,
                    detail: {basePreviewId: firstId, viewports: halfViewport, outputMode: 'bw'},
                }),
            ),
        ).resolves.toEqual(staleBase);
        await expect(
            capability.preview(
                request({
                    ownerId: 'other-owner',
                    visible: false,
                    detail: {basePreviewId: firstId, viewports: halfViewport, outputMode: 'bw'},
                }),
            ),
        ).resolves.toEqual(staleBase);
        await expect(
            capability.preview(
                request({
                    sourcePdfPath: requireDocumentRef('/docs/other.pdf'),
                    visible: false,
                    detail: {basePreviewId: firstId, viewports: halfViewport, outputMode: 'bw'},
                }),
            ),
        ).resolves.toEqual(staleBase);
        await expect(
            capability.preview(
                request({
                    documentRevision: 'rev-other',
                    visible: false,
                    detail: {basePreviewId: firstId, viewports: halfViewport, outputMode: 'bw'},
                }),
            ),
        ).resolves.toEqual(staleBase);
        expect(renders.pending).toHaveLength(1);

        const rebuilt = capability.preview(request({options: {...scanCleanupPreviewOptions, thickness: 1}}));
        await vi.waitFor(() => expect(renders.pending).toHaveLength(2));
        renders.pending[1]!.resolve(rendering(1, retainedBase));
        const rebuiltId = basePreviewIdOf(await rebuilt)!;
        expect(rebuiltId).not.toBe(firstId);
        await expect(detailOf(firstId, 'bw')).resolves.toEqual(staleBase);
        expect(renders.pending).toHaveLength(2);
        // A mixed detail refines whichever mode its base resolved to.
        const mixed = detailOf(rebuiltId, 'mixed');
        await vi.waitFor(() => expect(renders.pending).toHaveLength(3));
        renders.pending[2]!.resolve(rendering(1));
        await expect(mixed).resolves.toMatchObject({pageNumber: 1});
    });

    it("cancels its own owner's work and releases the source when the raw cache is invalidated", async () => {
        const capability = await loadCapability();
        const visible = capability.preview(request());
        await vi.waitFor(() => expect(renders.pending).toHaveLength(1));
        await expect(
            capability.cancelPreview({
                sourcePdfPath: requireDocumentRef('/docs/scan.pdf'),
                ownerId: 'someone-else',
                documentRevision: 'revision-1',
            }),
        ).resolves.toBe(false);
        await expect(
            capability.cancelPreview({
                sourcePdfPath: requireDocumentRef('/docs/scan.pdf'),
                ownerId: 'owner-1',
                documentRevision: 'revision-1',
                invalidateRawCache: true,
            }),
        ).resolves.toBe(true);
        await expect(visible).resolves.toEqual({canceled: true});
        await vi.waitFor(() => expect(destroyed.count).toBe(1));
    });
});

describe('browser scan cleanup preview plan', () => {
    afterEach(() => {
        for (const path of [
            '@app/platform/browser-api/createIndexedDbScanCleanupDetectionResultStore',
            '@app/platform/browser-api/browserScanCleanupSources',
            '@app/platform/browser-api/runBrowserScanCleanupDetection',
        ]) {
            vi.doUnmock(path);
        }
    });

    it.each([2, 1025])('retains the selected page evidence for an unmatched preview of %s pages', async (pageCount) => {
        vi.resetModules();
        const {createMemoryScanCleanupDetectionResultStore} =
            await import('@evb/scan-cleanup/core/createMemoryScanCleanupDetectionResultStore');
        const store = createMemoryScanCleanupDetectionResultStore(pageCount);
        const pageNumber = requirePageNumber(1);
        const record = cast<IScanCleanupDetectionResult>({
            pageNumber,
            classification: 'two-page-spread',
            confidence: 1,
            cutterXPx: 877,
            tier1Verdict: 'two-page-spread',
            reconciled: true,
            clusterAgreement: 1,
            documentPrior: {agreementStrength: 0.8},
            recommendedOutputMode: 'mixed',
            softAlphaForegroundRecommendation: true,
            pagePlanEvidence: {
                pageNumber,
                rotationDegrees: 0,
                layoutClassification: 'two-page-spread',
                outputs: {},
            },
            sourcePageMetadata: {
                pageNumber,
                xPoints: 0,
                yPoints: 0,
                widthPoints: 842,
                heightPoints: 634,
                rotation: 0,
                sourceDpi: 150,
                renderBox: 'mediabox',
            },
        });
        vi.doMock('@app/platform/browser-api/createIndexedDbScanCleanupDetectionResultStore', () => ({
            createIndexedDbScanCleanupDetectionResultStore: async () => store,
        }));
        vi.doMock('@app/platform/browser-api/browserScanCleanupSources', () => ({
            borrowBrowserScanCleanupSource: () => ({
                opened: Promise.resolve({pageSizes: Array.from({length: pageCount})}),
                release() {},
            }),
        }));
        vi.doMock('@app/platform/browser-api/runBrowserScanCleanupDetection', () => ({
            runBrowserScanCleanupDetection: async ({resultStore}: {resultStore: typeof store}) => {
                await resultStore.append(record);
                return {
                    resultStore,
                    results: [record],
                    blankPageCount: 0,
                };
            },
        }));
        const {createBrowserScanCleanupDetectionOwner} = await import('@app/platform/browser-api/createBrowserScanCleanupDetectionOwner');
        const {narrowScanCleanupPreviewRequestToPage} = await import('@contracts/scan-cleanup/narrowScanCleanupPreviewRequestToPage');
        const owner = createBrowserScanCleanupDetectionOwner();
        const detection = request({
            options: {
                ...scanCleanupPreviewOptions,
                matchPageSize: false,
                pageOverrides: {'2': cast({rotationDegrees: 90})},
            },
        });
        const job = await owner.detectAll(detection);
        await vi.waitFor(async () => expect((await owner.getDetectionJobState(job.jobId, detection))?.status).toBe('completed'));
        const preview = narrowScanCleanupPreviewRequestToPage(detection);
        const planned = await owner.resolvePreviewPagePlan(preview);
        expect(planned).toMatchObject({
            layoutByPage: {'1': 'two-page-spread'},
            pagePlanEvidence: record.pagePlanEvidence,
            sourcePageMetadata: record.sourcePageMetadata,
            documentPrior: record.documentPrior,
            outputModeRecommendation: 'mixed',
            softAlphaForegroundRecommendation: true,
        });
        const explicitOutput = await owner.resolvePreviewPagePlan({
            ...preview,
            options: {
                ...preview.options,
                pageOverrideDefaults: createScanCleanupPageOverride({outputModeOverride: 'bw'}),
            },
        });
        expect(explicitOutput.pagePlanEvidence).toEqual(record.pagePlanEvidence);
        expect(explicitOutput.outputModeRecommendation).toBeUndefined();
        expect(explicitOutput.softAlphaForegroundRecommendation).toBeUndefined();
        const changed = await owner.resolvePreviewPagePlan({
            ...preview,
            options: {
                ...preview.options,
                crop: false,
            },
        });
        expect(changed.pagePlanEvidence).toBeUndefined();
        owner.closeSource(requireDocumentRef(detection.sourcePdfPath));
    });

    it('keeps a live preview page plan and all layouts in one snapshot during reconciliation', async () => {
        vi.resetModules();
        const {createMemoryScanCleanupDetectionResultStore} =
            await import('@evb/scan-cleanup/core/createMemoryScanCleanupDetectionResultStore');
        const store = createMemoryScanCleanupDetectionResultStore(2000, 1);
        const result = (
            pageNumber: number,
            classification: IScanCleanupDetectionResult['classification'],
        ): IScanCleanupDetectionResult => ({
            pageNumber: requirePageNumber(pageNumber),
            revision: 1,
            classification,
            confidence: 1,
            cutterXPx: null,
            tier1Verdict: classification,
            reconciled: true,
            clusterAgreement: 1,
            documentPrior: null,
            pagePlanEvidence: {
                pageNumber: requirePageNumber(pageNumber),
                rotationDegrees: 0,
                layoutClassification: classification,
                outputs: {},
            },
        });
        await store.append(result(1, 'two-page-spread'));
        await store.append(result(2000, 'two-page-spread'));
        const walk = store.forEachChunk;
        let reconciled = false;
        store.forEachChunk = (callback) =>
            walk(async (rows, firstPageNumber) => {
                await callback(rows, firstPageNumber);
                if (!reconciled) {
                    reconciled = true;
                    await store.replace(1, result(1, 'single-uncut-page'));
                    await store.replace(2000, result(2000, 'single-uncut-page'));
                }
            });
        const running = Promise.withResolvers<undefined>();
        const entered = Promise.withResolvers<undefined>();
        vi.doMock('@app/platform/browser-api/createIndexedDbScanCleanupDetectionResultStore', () => ({
            createIndexedDbScanCleanupDetectionResultStore: async () => store,
        }));
        vi.doMock('@app/platform/browser-api/browserScanCleanupSources', () => ({
            borrowBrowserScanCleanupSource: () => ({
                opened: Promise.resolve({pageSizes: Array.from({length: 2000})}),
                release() {},
            }),
        }));
        vi.doMock('@app/platform/browser-api/runBrowserScanCleanupDetection', () => ({
            runBrowserScanCleanupDetection: async () => {
                entered.resolve(undefined);
                await running.promise;
                return {
                    resultStore: store,
                    results: [],
                    blankPageCount: 0,
                };
            },
        }));
        const {createBrowserScanCleanupDetectionOwner} = await import('@app/platform/browser-api/createBrowserScanCleanupDetectionOwner');
        const owner = createBrowserScanCleanupDetectionOwner();
        const preview = request({layoutByPage: {'2000': 'single-uncut-page'}});
        await owner.detectAll(preview);
        await entered.promise;
        try {
            const snapshot = await owner.resolvePreviewPagePlan(preview);
            expect(snapshot.layoutByPage?.['2000']).toBe(snapshot.layoutByPage?.['1']);
            expect(snapshot.pagePlanEvidence?.layoutClassification).toBe(snapshot.layoutByPage?.['1']);
            await store.replace(1, result(1, 'single-uncut-page'));
            await store.replace(2000, result(2000, 'single-uncut-page'));
            const next = await owner.resolvePreviewPagePlan(preview);
            expect(next.layoutByPage?.['2000']).toBe('single-uncut-page');
            expect(next.pagePlanEvidence?.layoutClassification).toBe('single-uncut-page');
            expect(snapshot.layoutByPage?.['1']).toBe('two-page-spread');
        } finally {
            running.resolve(undefined);
            owner.closeSource(requireDocumentRef(preview.sourcePdfPath));
        }
    });

    it('reads a reconciled layout a running detection replaced since the last preview', async () => {
        vi.resetModules();
        const {createMemoryScanCleanupDetectionResultStore} =
            await import('@evb/scan-cleanup/core/createMemoryScanCleanupDetectionResultStore');
        const result = (classification: 'two-page-spread' | 'single-uncut-page') =>
            cast<IScanCleanupDetectionResult>({
                pageNumber: requirePageNumber(1),
                revision: 2,
                classification,
                confidence: 1,
                cutterXPx: 1275,
                tier1Verdict: classification,
                reconciled: true,
                clusterAgreement: 1,
                documentPrior: null,
            });
        const running = Promise.withResolvers<undefined>();
        let liveStore: ReturnType<typeof createMemoryScanCleanupDetectionResultStore> | null = null;
        vi.doMock('@app/platform/browser-api/createIndexedDbScanCleanupDetectionResultStore', () => ({
            createIndexedDbScanCleanupDetectionResultStore: async (count: number) => createMemoryScanCleanupDetectionResultStore(count),
        }));
        vi.doMock('@app/platform/browser-api/browserScanCleanupSources', () => ({
            borrowBrowserScanCleanupSource: () => ({
                opened: Promise.resolve({pageSizes: Array.from({length: 2000})}),
                release() {},
            }),
        }));
        vi.doMock('@app/platform/browser-api/runBrowserScanCleanupDetection', () => ({
            runBrowserScanCleanupDetection: async ({
                resultStore,
            }: {
                resultStore: ReturnType<typeof createMemoryScanCleanupDetectionResultStore>;
            }) => {
                liveStore = resultStore;
                await resultStore.append(result('two-page-spread'));
                await running.promise;
                return {
                    resultStore,
                    results: [],
                    blankPageCount: 0,
                };
            },
        }));
        const {createBrowserScanCleanupDetectionOwner} = await import('@app/platform/browser-api/createBrowserScanCleanupDetectionOwner');
        const owner = createBrowserScanCleanupDetectionOwner();
        const preview = request({
            options: {
                ...scanCleanupPreviewOptions,
                outputMode: 'bw',
            },
        });
        await owner.detectAll(preview);
        await vi.waitFor(() => expect(liveStore?.resultCount).toBe(1));
        expect((await owner.resolvePreviewPagePlan(preview)).layoutByPage?.['1']).toBe('two-page-spread');

        await liveStore!.replace(1, result('single-uncut-page'));

        expect((await owner.resolvePreviewPagePlan(preview)).layoutByPage?.['1']).toBe('single-uncut-page');
        running.resolve(undefined);
        owner.closeSource(requireDocumentRef('/docs/scan.pdf'));
    });

    it('matches the canvas to every detected page, not only the ones the renderer still keeps', async () => {
        vi.resetModules();
        const pageCount = 1025;
        const {createMemoryScanCleanupDetectionResultStore} =
            await import('@evb/scan-cleanup/core/createMemoryScanCleanupDetectionResultStore');
        const {
            addScanCleanupDocumentCanvasPage,
            createScanCleanupDocumentCanvasAccumulator,
            resolveScanCleanupProvisionalDocumentCanvasFromAccumulator,
        } = await import('@evb/scan-cleanup/core/policy/documentCanvas');
        const spread = (pageNumber: number) =>
            cast<IScanCleanupDetectionResult>({
                pageNumber: requirePageNumber(pageNumber),
                revision: 2,
                classification: 'two-page-spread',
                confidence: 1,
                cutterXPx: 1275,
                tier1Verdict: 'two-page-spread',
                reconciled: true,
                clusterAgreement: 1,
                documentPrior: null,
            });
        vi.doMock('@app/platform/browser-api/createIndexedDbScanCleanupDetectionResultStore', () => ({
            createIndexedDbScanCleanupDetectionResultStore: async (count: number) => createMemoryScanCleanupDetectionResultStore(count),
        }));
        vi.doMock('@app/platform/browser-api/browserScanCleanupSources', () => ({
            borrowBrowserScanCleanupSource: () => ({
                opened: Promise.resolve({pageSizes: Array.from({length: pageCount})}),
                release() {},
            }),
        }));
        vi.doMock('@app/platform/browser-api/runBrowserScanCleanupDetection', () => ({
            runBrowserScanCleanupDetection: async ({
                resultStore,
            }: {
                resultStore: ReturnType<typeof createMemoryScanCleanupDetectionResultStore>;
            }) => {
                for (let page = 1; page <= pageCount; page += 1) {
                    await resultStore.append(spread(page));
                }
                return {
                    resultStore,
                    results: [],
                    blankPageCount: 0,
                };
            },
        }));
        const {createBrowserScanCleanupDetectionOwner} = await import('@app/platform/browser-api/createBrowserScanCleanupDetectionOwner');
        const owner = createBrowserScanCleanupDetectionOwner();
        const preview = request({
            options: {
                ...scanCleanupPreviewOptions,
                outputMode: 'bw',
            },
        });
        const job = await owner.detectAll(preview);
        await vi.waitFor(async () => expect((await owner.getDetectionJobState(job.jobId, preview))?.status).toBe('completed'));
        // The renderer keeps only its last 256 layouts.
        const kept = Object.fromEntries(
            Array.from({length: 256}, (_, index) => [String(pageCount - 255 + index), 'two-page-spread' as const]),
        );

        const planned = await owner.resolvePreviewPagePlan({
            ...preview,
            layoutByPage: kept,
            layoutDetectionComplete: true,
        });

        expect(Object.keys(planned.layoutByPage ?? {})).toHaveLength(pageCount);
        const accumulator = createScanCleanupDocumentCanvasAccumulator();
        for (let page = 1; page <= pageCount; page += 1) {
            addScanCleanupDocumentCanvasPage(
                accumulator,
                {
                    pageNumber: page,
                    xPoints: 0,
                    yPoints: 0,
                    widthPoints: 1224,
                    heightPoints: 792,
                    rotation: 0,
                },
                planned.options,
                planned.layoutByPage?.[String(page)],
            );
        }
        expect(resolveScanCleanupProvisionalDocumentCanvasFromAccumulator(accumulator, 150, planned.options, true)?.widthPoints).toBe(612);
        owner.closeSource(requireDocumentRef('/docs/scan.pdf'));
    });
});

describe('browser OCR raster size', () => {
    it('renders a UserUnit page in physical units and enforces the pixel guard on its physical size', async () => {
        const {getBrowserOcrRasterSize, renderBrowserOcrRaster} = await import('@app/platform/browser-api/browserOcrRaster');
        vi.stubGlobal('document', {createElement: () => ({getContext: () => ({})})});
        onTestFinished(() => {
            vi.unstubAllGlobals();
        });
        const renderedWidths: number[] = [];
        const userUnit = 10;
        const page = cast<Parameters<typeof renderBrowserOcrRaster>[0]>({
            getViewport: ({scale}: {scale: number}) => ({
                width: 612 * scale * userUnit,
                height: 792 * scale * userUnit,
                userUnit,
                scale,
                rotation: 0,
                transform: [scale * userUnit, 0, 0, -scale * userUnit, 0, 792 * scale * userUnit],
                clone: () => page.getViewport({scale}),
            }),
            render: ({viewport}: {viewport: {width: number}}) => {
                renderedWidths.push(viewport.width);
                return {promise: Promise.reject(new Error('rendered'))};
            },
        });

        // A 612x792 page with UserUnit 10 is physically 85x110 inches. At 85 DPI
        // it is 7225x9350 pixels (above the 45M pixel guard), matching desktop Poppler.
        expect(getBrowserOcrRasterSize(page, 85)).toEqual({width: 7225, height: 9350});
        await expect(renderBrowserOcrRaster(page, 85, new AbortController().signal)).rejects.toThrow('7225 x 9350 pixels, above the limit');
        // At 30 DPI it is physically 2550x3300 pixels and renders at physical scale.
        expect(getBrowserOcrRasterSize(page, 30)).toEqual({width: 2550, height: 3300});
        await expect(renderBrowserOcrRaster(page, 30, new AbortController().signal)).rejects.toThrow('rendered');
        expect(renderedWidths).toEqual([(612 * 10 * 30) / 72]);
    });
});

describe('browser OCR lanes', () => {
    afterEach(() => {
        vi.unstubAllGlobals();
    });

    async function resolveLanes(
        navigatorFields: {
            hardwareConcurrency?: number;
            deviceMemory?: number;
        },
        ...args: Parameters<typeof import('@app/platform/browser-api/browserOcrEngineClient').resolveBrowserOcrLanes>
    ) {
        vi.stubGlobal('navigator', navigatorFields);
        const {resolveBrowserOcrLanes} = await import('@app/platform/browser-api/browserOcrEngineClient');
        return resolveBrowserOcrLanes(...args);
    }

    it('runs more than eight lanes on a many-core device with memory for them', async () => {
        expect(
            await resolveLanes({
                hardwareConcurrency: 32,
                deviceMemory: 8,
            }),
        ).toEqual({
            lanes: 21,
            preprocessLanes: 0,
            maxChunkPages: 1,
        });
    });

    it('keeps one core free and stays within half the reported memory', async () => {
        expect(
            (
                await resolveLanes({
                    hardwareConcurrency: 12,
                    deviceMemory: 8,
                })
            ).lanes,
        ).toBe(11);
    });

    // A 300 DPI letter page with two 15 MB models: ~406 MiB a Tesseract lane (the page's own raster
    // included), ~353 MiB a cleaning worker.
    const letter = [2_550 * 3_300, 30_000_000] as const;

    it('gives cleaning as many workers as its lanes need, within the same memory', async () => {
        // With each lane also holding its page's raster, ten lanes leave no memory for cleaning. Seven
        // lanes leave room for three cleaning workers, which feed six of them: more pages at once than
        // eight lanes with the two workers that fit beside them.
        expect(
            await resolveLanes(
                {
                    hardwareConcurrency: 32,
                    deviceMemory: 8,
                },
                ...letter,
                'clean',
            ),
        ).toEqual({
            lanes: 7,
            preprocessLanes: 3,
            maxChunkPages: 1,
        });
        expect(
            await resolveLanes(
                {
                    hardwareConcurrency: 12,
                    deviceMemory: 32,
                },
                ...letter,
                'clean',
            ),
        ).toEqual({
            lanes: 10,
            preprocessLanes: 5,
            maxChunkPages: 1,
        });
    });

    it('gives a polarity check a quarter of its lanes', async () => {
        expect(
            await resolveLanes(
                {
                    hardwareConcurrency: 10,
                    deviceMemory: 8,
                },
                ...letter,
                'polarity-only',
            ),
        ).toEqual({
            lanes: 8,
            preprocessLanes: 2,
            maxChunkPages: 1,
        });
    });

    it('trades a lane for a second cleaning worker when memory is tight', async () => {
        // An unreported device: four lanes fit with one cleaning worker, which feeds two.
        expect(await resolveLanes({hardwareConcurrency: 8}, ...letter, 'clean')).toEqual({
            lanes: 3,
            preprocessLanes: 2,
            maxChunkPages: 1,
        });
    });

    it('keeps a 4 GiB device to one lane', async () => {
        expect(
            await resolveLanes(
                {
                    hardwareConcurrency: 32,
                    deviceMemory: 4,
                },
                ...letter,
                'clean',
            ),
        ).toEqual({
            lanes: 1,
            preprocessLanes: 1,
            maxChunkPages: 1,
        });
    });

    it('accounts for extra page-owned rasters held simultaneously across a multi-script chunk', async () => {
        // Large 41 MP foldout page (~164 MB per RGBA raster): on an 8 GiB host (4 GiB OCR budget),
        // 4 single-script lanes fit (4029 MB <= 4295 MB), while holding 6 page-owned rasters
        // simultaneously across a multi-script chunk pushes 4 lanes past budget (4357 MB > 4295 MB).
        const largePagePixels = 41_000_000;
        const multiModels = 50_000_000;
        const singleScript = await resolveLanes({hardwareConcurrency: 16, deviceMemory: 8}, largePagePixels, multiModels, undefined, 1);
        const multiScriptChunk = await resolveLanes({hardwareConcurrency: 16, deviceMemory: 8}, largePagePixels, multiModels, undefined, 6);
        expect(singleScript).toEqual({lanes: 4, preprocessLanes: 0, maxChunkPages: 1});
        expect(multiScriptChunk).toEqual({lanes: 3, preprocessLanes: 0, maxChunkPages: 6});
    });

    it('shrinks multi-script maxChunkPages on a 2 GiB browser and in 1-lane fallbacks when 6 rasters exceed budget', async () => {
        const {OCR_LANGUAGE_MODEL_BYTES} = await import('@contracts/ocrLanguages');
        const engHebBytes = OCR_LANGUAGE_MODEL_BYTES.eng + OCR_LANGUAGE_MODEL_BYTES.heb;
        const page6000Sq = 6_000 * 6_000;

        // 2 GiB browser (1 GiB OCR budget) with 6 x 6000x6000 eng+heb pages:
        // with preprocessing (even polarity-only), 1 lane + 1 cleanup worker leaves no room for extra rasters -> maxChunkPages = 1.
        expect(await resolveLanes({hardwareConcurrency: 4, deviceMemory: 2}, page6000Sq, engHebBytes, 'polarity-only', 6)).toEqual({
            lanes: 1,
            preprocessLanes: 1,
            maxChunkPages: 1,
        });
        expect(await resolveLanes({hardwareConcurrency: 4, deviceMemory: 2}, page6000Sq, engHebBytes, 'clean', 6)).toEqual({
            lanes: 1,
            preprocessLanes: 1,
            maxChunkPages: 1,
        });
        // Without preprocessing on 2 GiB, 6 rasters (864 MB) + 1 lane (691 MB) exceed 1 GiB, shrinking to 2 affordable rasters;
        // a 7000x7000 page shrinks all the way to 1.
        expect(await resolveLanes({hardwareConcurrency: 4, deviceMemory: 2}, page6000Sq, engHebBytes, undefined, 6)).toEqual({
            lanes: 1,
            preprocessLanes: 0,
            maxChunkPages: 2,
        });
        expect(await resolveLanes({hardwareConcurrency: 4, deviceMemory: 2}, 7_000 * 7_000, engHebBytes, undefined, 6)).toEqual({
            lanes: 1,
            preprocessLanes: 0,
            maxChunkPages: 1,
        });

        // 8 GiB browser 1-lane fallback when even 1 lane + cleanup + 6 huge rasters exceed 4 GiB.
        expect(await resolveLanes({hardwareConcurrency: 8, deviceMemory: 8}, 9_000 * 9_000, engHebBytes, 'clean', 6)).toEqual({
            lanes: 1,
            preprocessLanes: 1,
            maxChunkPages: 1,
        });
    });

    it('sizes lanes and maxChunkPages cleanly for a 4-language selection (including ell -> grc sub-language closure) on a 4 GiB profile', async () => {
        const {OCR_LANGUAGE_MODEL_BYTES, withOcrModelSublanguages} = await import('@contracts/ocrLanguages');
        const closure = withOcrModelSublanguages(['eng', 'rus', 'ell', 'heb']);
        expect(closure).toEqual(['eng', 'rus', 'ell', 'grc', 'heb']);
        const closureBytes = closure.reduce((sum, code) => sum + OCR_LANGUAGE_MODEL_BYTES[code], 0);

        // Standard 300 DPI letter page on a 4 GiB profile keeps 1 lane and full 6-page multi-script chunk.
        expect(await resolveLanes({hardwareConcurrency: 8, deviceMemory: 4}, 2_550 * 3_300, closureBytes, 'clean', 6)).toEqual({
            lanes: 1,
            preprocessLanes: 1,
            maxChunkPages: 6,
        });
        // Large 45 MP foldout with polarity-only shrinks maxChunkPages to fit inside the 2 GiB OCR budget.
        expect(await resolveLanes({hardwareConcurrency: 8, deviceMemory: 4}, 7_500 * 6_000, closureBytes, 'polarity-only', 6)).toEqual({
            lanes: 1,
            preprocessLanes: 1,
            maxChunkPages: 2,
        });
        // Large 40 MP foldout with full cleanup shrinks maxChunkPages all the way to 1.
        expect(await resolveLanes({hardwareConcurrency: 8, deviceMemory: 4}, 6_400 * 6_250, closureBytes, 'clean', 6)).toEqual({
            lanes: 1,
            preprocessLanes: 1,
            maxChunkPages: 1,
        });
    });
});

describe('browser OCR worker WASM split', () => {
    afterEach(() => {
        vi.resetModules();
        vi.unstubAllGlobals();
    });

    it('routes recognition and preprocessing to separate worker scripts so Tesseract workers never load scan-cleanup WASM', async () => {
        vi.resetModules();
        const spawned: Array<{
            url: string;
            terminated: boolean;
            listeners: Map<string, Set<(event: unknown) => void>>;
            messages: unknown[];
        }> = [];

        class FakeWorker {
            public readonly record: (typeof spawned)[number];
            public constructor(url: string | URL) {
                this.record = {
                    url: String(url),
                    terminated: false,
                    listeners: new Map(),
                    messages: [],
                };
                spawned.push(this.record);
            }
            public addEventListener(type: string, listener: (event: unknown) => void) {
                const set = this.record.listeners.get(type) ?? new Set();
                set.add(listener);
                this.record.listeners.set(type, set);
            }
            public removeEventListener(type: string, listener: (event: unknown) => void) {
                this.record.listeners.get(type)?.delete(listener);
            }
            public postMessage(message: {id: number; type: string}) {
                this.record.messages.push(message);
                queueMicrotask(() => {
                    const data =
                        message.type === 'preprocess'
                            ? {
                                  image: new Uint8Array([80, 53, 10, 49, 32, 49, 10, 50, 53, 53, 10, 0]),
                                  width: 1,
                                  height: 1,
                              }
                            : {
                                  passes: [
                                      {
                                          stderr: '',
                                          outputs: [new Uint8Array([37, 80, 68, 70, 45])],
                                      },
                                  ],
                              };
                    for (const listener of this.record.listeners.get('message') ?? []) {
                        listener({
                            data: {
                                id: message.id,
                                ok: true,
                                type: message.type,
                                data,
                            },
                        });
                    }
                });
            }
            public terminate() {
                this.record.terminated = true;
            }
        }

        vi.stubGlobal('Worker', FakeWorker);
        const {preprocessBrowserOcrRaster, runBrowserOcrEngine} = await import('@app/platform/browser-api/browserOcrEngineClient');

        const cleaned = await preprocessBrowserOcrRaster(
            {
                image: new Uint8Array([80, 54, 10, 49, 32, 49, 10, 50, 53, 53, 10, 0, 0, 0]),
                mode: 'polarity-only',
                dpi: 150,
            },
            new AbortController().signal,
        );
        expect(cleaned.width).toBe(1);

        const recognized = await runBrowserOcrEngine(
            {
                image: new Uint8Array([80, 53, 10, 49, 32, 49, 10, 50, 53, 53, 10, 0]),
                passes: [createTesseractPassPlan({outputBase: '/work/out', languages: ['eng'], dpi: 150})],
            },
            new AbortController().signal,
        );
        expect(recognized.passes).toHaveLength(1);

        expect(spawned).toHaveLength(2);
        expect(spawned[0]!.url).toContain('browserOcrPreprocess.worker.ts');
        expect(spawned[1]!.url).toContain('browserOcrEngine.worker.ts');
        expect(spawned[0]!.url).not.toBe(spawned[1]!.url);
    });
});

describe('browser OCR request cancellation', () => {
    afterEach(() => {
        vi.resetModules();
    });

    it('releases the rendered tiles of a page that reaches a worker after its job was canceled', async () => {
        vi.resetModules();
        const {preprocessBrowserOcrRaster} = await import('@app/platform/browser-api/browserOcrEngineClient');
        const close = vi.fn();
        const controller = new AbortController();
        controller.abort(new DOMException('OCR was canceled', 'AbortError'));

        await expect(
            preprocessBrowserOcrRaster(
                {
                    image: {
                        width: 1,
                        height: 1,
                        tiles: [{close}],
                    } as never,
                    mode: 'clean',
                    dpi: 300,
                },
                controller.signal,
            ),
        ).rejects.toThrow('OCR was canceled');
        expect(close).toHaveBeenCalledOnce();
    });
});

describe('browser OCR OPFS checkpoints and streaming finalization', () => {
    function createFakeOpfsPort() {
        const files = new Map<string, Uint8Array>();
        return {
            files,
            async list(dir: string) {
                const prefix = `${dir}/`;
                return [
                    ...new Set(
                        [...files.keys()].filter((path) => path.startsWith(prefix)).map((path) => path.slice(prefix.length).split('/')[0]!),
                    ),
                ];
            },
            async read(path: string) {
                const bytes = files.get(path);
                if (!bytes) {
                    throw new DOMException(`Missing ${path}`, 'NotFoundError');
                }
                return bytes.slice();
            },
            async writeAtomic(path: string, bytes: Uint8Array) {
                files.set(path, bytes.slice());
            },
            async remove(path: string) {
                files.delete(path);
                const prefix = `${path}/`;
                for (const key of [...files.keys()]) {
                    if (key.startsWith(prefix)) {
                        files.delete(key);
                    }
                }
            },
        };
    }

    it('stages per-page checkpoints in OPFS, reads bounded sorted chunks, sweeps stale dirs, and cleans up', async () => {
        const {createBrowserOcrCheckpointStore, sweepStaleBrowserOcrCheckpoints} =
            await import('@app/platform/browser-api/browserOcrCheckpoints');
        const port = createFakeOpfsPort();
        const staleCreatedAt = Date.now() - 25 * 60 * 60 * 1000;
        await port.writeAtomic(
            'ocr-checkpoints/stale-job/meta.json',
            new TextEncoder().encode(JSON.stringify({createdAt: staleCreatedAt})),
        );
        await port.writeAtomic('ocr-checkpoints/stale-job/page-1.layer.json', new Uint8Array([1, 2, 3]));

        const store = await createBrowserOcrCheckpointStore(port, 'job-active');
        expect(store.storageKind).toBe('opfs');

        // The store's own sweep may still hold the stale directory, so this one skips it.
        await sweepStaleBrowserOcrCheckpoints(port);
        await vi.waitFor(() => expect(port.files.has('ocr-checkpoints/stale-job/page-1.layer.json')).toBe(false));
        expect(port.files.has('ocr-checkpoints/job-active/meta.json')).toBe(true);

        // Stage pages out of order and verify sorted bounded chunk iteration.
        for (const pageNumber of [3, 1, 5, 2, 4]) {
            await store.stagePage(recognizedPage(pageNumber));
        }
        expect(store.getPageCount()).toBe(5);
        expect(port.files.has('ocr-checkpoints/job-active/page-3.layer.json')).toBe(true);
        const record = JSON.parse(new TextDecoder().decode(port.files.get('ocr-checkpoints/job-active/page-3.json')!)) as Record<
            string,
            unknown
        >;
        expect(record).toEqual({
            version: 2,
            pageNumber: 3,
            layerSha256: await sha256Hex(port.files.get('ocr-checkpoints/job-active/page-3.layer.json')!),
        });

        const chunks: number[][] = [];
        for await (const chunk of store.iterateChunks({maxPages: 2})) {
            chunks.push(chunk.pageNumbers);
            expect(chunk.pageLayers.map(layerWord)).toEqual(chunk.pageNumbers.map((pageNumber) => `word${pageNumber}`));
        }
        expect(chunks).toEqual([[1, 2], [3, 4], [5]]);

        // A layer whose bytes no longer have the digest its record names is not written.
        const layerPath = 'ocr-checkpoints/job-active/page-4.layer.json';
        const tampered = port.files.get(layerPath)!.slice();
        tampered[tampered.indexOf(0x77)] = 0x57;
        port.files.set(layerPath, tampered);
        await expect(async () => {
            for await (const _chunk of store.iterateChunks({maxPages: 5})) {
                // Reading the chunk is what refuses it.
            }
        }).rejects.toThrow('page 4');

        await store.cleanup();
        expect([...port.files.keys()]).toEqual([]);
    });

    it('rejects staging an oversized (>16 MiB) page layer before writing to OPFS or memory fallback', async () => {
        const {createBrowserOcrCheckpointStore, getBrowserOcrMemoryFallbackBytes} =
            await import('@app/platform/browser-api/browserOcrCheckpoints');
        const port = createFakeOpfsPort();
        const store = await createBrowserOcrCheckpointStore(port, 'job-oversized');
        const oversizedPage = recognizedPage(1, 'a'.repeat(OCR_STRUCTURED_PAGE_LAYER_MAX_BYTES));
        const memoryBefore = getBrowserOcrMemoryFallbackBytes();

        try {
            await expect(store.stagePage(oversizedPage)).rejects.toThrow(RangeError);
            expect(store.getPageCount()).toBe(0);
            expect(port.files.has('ocr-checkpoints/job-oversized/page-1.layer.json')).toBe(false);
            expect(port.files.has('ocr-checkpoints/job-oversized/page-1.json')).toBe(false);
            expect(getBrowserOcrMemoryFallbackBytes()).toBe(memoryBefore);
        } finally {
            await store.cleanup();
        }
    });

    it('keeps a checkpoint directory another tab holds past the TTL and reaps a free one only once its age is witnessed', async () => {
        const {sweepStaleBrowserOcrCheckpoints} = await import('@app/platform/browser-api/browserOcrCheckpoints');
        const port = createFakeOpfsPort();
        const day = 24 * 60 * 60 * 1000;
        const now = Date.now();
        // Another tab's job has run for two days and still holds its directory.
        await port.writeAtomic(
            'ocr-checkpoints/other-tab-job/meta.json',
            new TextEncoder().encode(JSON.stringify({createdAt: now - 2 * day})),
        );
        await port.writeAtomic('ocr-checkpoints/other-tab-job/page-1.pdf', new Uint8Array([1]));
        // A crash left this one without its meta.json, so nothing records its age.
        await port.writeAtomic('ocr-checkpoints/malformed-job/page-1.pdf', new Uint8Array([2]));
        const otherTabDone = Promise.withResolvers<void>();
        const otherTabHolds = Promise.withResolvers<void>();
        const otherTabLock = navigator.locks.request('evb-ocr-checkpoint:ocr-checkpoints/other-tab-job', () => {
            otherTabHolds.resolve();
            return otherTabDone.promise;
        });
        await otherTabHolds.promise;
        try {
            await sweepStaleBrowserOcrCheckpoints(port, now);
            expect(port.files.has('ocr-checkpoints/other-tab-job/page-1.pdf')).toBe(true);
            expect(port.files.has('ocr-checkpoints/malformed-job/page-1.pdf')).toBe(true);

            await sweepStaleBrowserOcrCheckpoints(port, now + 2 * day);
            expect(port.files.has('ocr-checkpoints/other-tab-job/page-1.pdf')).toBe(true);
            expect(port.files.has('ocr-checkpoints/malformed-job/page-1.pdf')).toBe(false);
        } finally {
            otherTabDone.resolve();
            await otherTabLock;
        }

        // Once the other tab is gone, its stale directory goes too.
        await sweepStaleBrowserOcrCheckpoints(port, now + 2 * day);
        expect(port.files.has('ocr-checkpoints/other-tab-job/page-1.pdf')).toBe(false);
    });

    it('never recreates a checkpoint directory an overlapping sweep removed first', async () => {
        const {sweepStaleBrowserOcrCheckpoints} = await import('@app/platform/browser-api/browserOcrCheckpoints');
        const port = createFakeOpfsPort();
        const day = 24 * 60 * 60 * 1000;
        const now = Date.now();
        await port.writeAtomic(
            'ocr-checkpoints/abandoned-job/meta.json',
            new TextEncoder().encode(JSON.stringify({createdAt: now - 2 * day})),
        );
        await port.writeAtomic('ocr-checkpoints/abandoned-job/page-1.pdf', new Uint8Array([1]));
        // A second tab's sweep lists the directory, then waits while this tab's sweep removes it.
        const firstSweepDone = Promise.withResolvers<void>();
        let listed = false;
        const slowPort = {
            ...port,
            async list(dir: string) {
                const names = await port.list(dir);
                if (!listed) {
                    listed = true;
                    await firstSweepDone.promise;
                }
                return names;
            },
        };
        const slowSweep = sweepStaleBrowserOcrCheckpoints(slowPort, now);
        await vi.waitFor(() => expect(listed).toBe(true));

        await sweepStaleBrowserOcrCheckpoints(port, now);
        expect([...port.files.keys()]).toEqual([]);
        firstSweepDone.resolve();
        await slowSweep;

        expect([...port.files.keys()]).toEqual([]);
    });

    it('reaps a directory stamped by a clock that ran ahead once its recorded witness is past the TTL', async () => {
        const {sweepStaleBrowserOcrCheckpoints} = await import('@app/platform/browser-api/browserOcrCheckpoints');
        const port = createFakeOpfsPort();
        const day = 24 * 60 * 60 * 1000;
        const now = Date.now();
        // The tab that wrote this stamped it two days ahead of the clock the sweeps read.
        await port.writeAtomic('ocr-checkpoints/ahead-job/meta.json', new TextEncoder().encode(JSON.stringify({createdAt: now + 2 * day})));
        await port.writeAtomic('ocr-checkpoints/ahead-job/page-1.pdf', new Uint8Array([1]));

        await sweepStaleBrowserOcrCheckpoints(port, now);
        expect(port.files.has('ocr-checkpoints/ahead-job/page-1.pdf')).toBe(true);
        expect(JSON.parse(new TextDecoder().decode(port.files.get('ocr-checkpoints/ahead-job/unowned-since.json')))).toEqual({since: now});

        // The stamp is now in the past and half a day old, but the directory has been free for longer than the TTL.
        await sweepStaleBrowserOcrCheckpoints(port, now + 2.5 * day);
        expect(port.files.has('ocr-checkpoints/ahead-job/page-1.pdf')).toBe(false);
    });

    it('latches to memory after OPFS hits QuotaExceededError, reads mixed OPFS + memory checkpoints, and aborts chunk iteration on signal', async () => {
        const {createBrowserOcrCheckpointStore} = await import('@app/platform/browser-api/browserOcrCheckpoints');
        const port = createFakeOpfsPort();
        let writes = 0;
        port.writeAtomic = async (path, bytes) => {
            writes += 1;
            // Write 1 = meta.json, write 2 = page-1.layer.json, write 3 = page-1.json; page 2 hits quota.
            if (writes > 3) {
                throw new DOMException('Quota exceeded', 'QuotaExceededError');
            }
            port.files.set(path, bytes.slice());
        };
        const store = await createBrowserOcrCheckpointStore(port, 'job-quota');
        await store.stagePage(recognizedPage(1, 'one'));
        await store.stagePage(recognizedPage(2, 'two'));
        const writesAfterQuota = writes;
        await store.stagePage(recognizedPage(3, 'three'));
        // Page 1 stays in OPFS, page 2 tripped quota into memory, and page 3 skipped OPFS writes completely.
        expect(store.getPageCount()).toBe(3);
        expect(port.files.has('ocr-checkpoints/job-quota/page-1.layer.json')).toBe(true);
        expect(port.files.has('ocr-checkpoints/job-quota/page-2.layer.json')).toBe(false);
        expect(port.files.has('ocr-checkpoints/job-quota/page-3.layer.json')).toBe(false);
        expect(writes).toBe(writesAfterQuota);

        // Mixed OPFS (page 1) + memory fallback (pages 2, 3) readback yields all 3 pages in order.
        const readBack: Array<{page: number; word: string}> = [];
        for await (const chunk of store.iterateChunks({maxPages: 2})) {
            chunk.pageNumbers.forEach((page, index) => {
                readBack.push({page, word: layerWord(chunk.pageLayers[index]!)});
            });
        }
        expect(readBack).toEqual([
            {page: 1, word: 'one'},
            {page: 2, word: 'two'},
            {page: 3, word: 'three'},
        ]);

        const controller = new AbortController();
        const yielded: number[] = [];
        await expect(async () => {
            for await (const chunk of store.iterateChunks({maxPages: 1, signal: controller.signal})) {
                yielded.push(...chunk.pageNumbers);
                controller.abort(new DOMException('Canceled', 'AbortError'));
            }
        }).rejects.toThrow('Canceled');
        expect(yielded).toEqual([1]);

        await store.cleanup();
        expect(store.getPageCount()).toBe(0);
        expect([...port.files.keys()]).toEqual([]);
    });

    it('streams browser OCR finalization across bounded chunks and cleans up OPFS checkpoints on completion and abort', async () => {
        vi.resetModules();
        const opfs = createFakeOpfsPort();
        const appendChunks: Array<{base: number; pageNumbers: number[]; layerCount: number}> = [];
        let abortAfterFirstChunk = false;
        const jobAbort = new AbortController();

        vi.doMock('@app/platform/browser-api/browserOcrEngineClient', () => ({
            resolveBrowserOcrLanes: () => ({
                lanes: 2,
                preprocessLanes: 1,
            }),
            preprocessBrowserOcrRaster: vi.fn(),
            runBrowserOcrEngine: vi.fn(async () => ({
                passes: [
                    {
                        stderr: '',
                        outputs: [engineHocr('hello')],
                    },
                ],
            })),
        }));
        vi.doMock('@app/platform/browser-api/browserOcrModels', () => ({
            ensureBrowserOcrModel: vi.fn(async () => undefined),
            readCachedOcrModel: vi.fn(async () => new Uint8Array([1])),
        }));
        vi.doMock('@app/platform/browser-api/browserOcrRaster', () => ({
            BROWSER_OCR_ANNOTATION_MODE: 1,
            getBrowserOcrRasterSize: () => ({width: 100, height: 100}),
            readPageSourceDpi: () => 150,
            renderBrowserOcrRaster: vi.fn(async () => ({image: new Uint8Array([80, 54, 10, 49, 32, 49, 10, 50, 53, 53, 10, 0, 0, 0])})),
        }));
        vi.doMock('@app/platform/browser-api/browserPageOpsWorkerClient', () => ({
            runBrowserPageOpsWorkerRequest: vi.fn(async () => ({
                format: 'evb-pdf-ocr-text-visibility',
                schemaVersion: 3,
                pages: [],
            })),
        }));
        vi.doMock('@app/platform/browser-api/loadBrowserPdfjsDocument', () => ({
            loadBrowserPdfjsDocument: vi.fn(async () => ({
                getPage: vi.fn(async () => ({
                    getTextContent: async () => ({items: []}),
                    getViewport: () => ({width: 612, height: 792, userUnit: 1}),
                    getOperatorList: async () => ({fnArray: [], argsArray: []}),
                    cleanup: () => undefined,
                })),
                loadingTask: {destroy: vi.fn(async () => undefined)},
            })),
        }));
        vi.doMock('@app/platform/browserDocumentStore', () => ({
            browserDocumentStore: {
                stores: async () => ({durable: {port: opfs}, memory: {port: opfs}}),
                getDocumentRevision: async () => ({token: 'drt1:browser:doc:1'}),
                readableBlob: async () => new Blob([new Uint8Array(100)]),
                stageAppend: async (_ref: string, _token: string, fn: (file: unknown, base: number) => Promise<number | null>) => {
                    const length = await fn({}, 100);
                    return length === null ? null : 'lease-1';
                },
            },
        }));
        vi.doMock('@app/platform/browser/browserStorePort', () => ({
            appendPdfMutationsToStoreFile: vi.fn(
                async (
                    _file: unknown,
                    base: number,
                    request: {
                        instructions: {pages: Array<{pageNumber: number; source: number}>};
                        pageLayers: Uint8Array[];
                    },
                ) => {
                    // Each instruction names its page's layer by its index in the request.
                    expect(request.instructions.pages.map((page) => page.source)).toEqual(request.pageLayers.map((_layer, index) => index));
                    expect(new Set(request.pageLayers.map(layerWord))).toEqual(new Set(['hello']));
                    appendChunks.push({
                        base,
                        pageNumbers: request.instructions.pages.map((page) => page.pageNumber),
                        layerCount: request.pageLayers.length,
                    });
                    if (abortAfterFirstChunk && appendChunks.length === 1) {
                        jobAbort.abort(new DOMException('Canceled mid-merge', 'AbortError'));
                    }
                    return {
                        pageCount: 20,
                        length: base + 50,
                        identityBindings: [],
                        sha256: String(appendChunks.length).padStart(64, 'a'),
                    };
                },
            ),
        }));

        try {
            const {runBrowserOcrJob} = await import('@app/platform/browser-api/browserOcrJob');
            const pages = Array.from({length: 20}, (_, index) => ({
                pageNumber: requirePageNumber(index + 1),
                languages: ['eng'],
            }));

            const outcome = await runBrowserOcrJob({
                sourceRef: requireDocumentRef('browser://documents/a/book.pdf'),
                selection: pages,
                options: {renderDpi: 150, supersessionPolicy: 'replace-all', replaceAllAcknowledged: true},
                signal: new AbortController().signal,
                emit: () => undefined,
            });
            expect(outcome.kind).toBe('written');
            if (outcome.kind === 'written') {
                expect(outcome.length).toBe(200);
                expect(outcome.sha256).toMatch(/^[a-f0-9]{64}$/u);
            }
            // 20 pages must finalize across two bounded chunks (16 + 4), chained by base offset.
            expect(appendChunks).toEqual([
                {base: 100, pageNumbers: Array.from({length: 16}, (_, i) => i + 1), layerCount: 16},
                {base: 150, pageNumbers: [17, 18, 19, 20], layerCount: 4},
            ]);
            // OPFS checkpoint directory must be cleanly removed after completion.
            expect([...opfs.files.keys()]).toEqual([]);

            // Abort between chunk 1 and chunk 2 must stop finalization and clean up OPFS checkpoints.
            appendChunks.length = 0;
            abortAfterFirstChunk = true;
            await expect(
                runBrowserOcrJob({
                    sourceRef: requireDocumentRef('browser://documents/a/book.pdf'),
                    selection: pages,
                    options: {renderDpi: 150, supersessionPolicy: 'replace-all', replaceAllAcknowledged: true},
                    signal: jobAbort.signal,
                    emit: () => undefined,
                }),
            ).rejects.toThrow('Canceled mid-merge');
            expect(appendChunks).toHaveLength(1);
            expect([...opfs.files.keys()]).toEqual([]);
        } finally {
            for (const path of [
                '@app/platform/browser-api/browserOcrEngineClient',
                '@app/platform/browser-api/browserOcrModels',
                '@app/platform/browser-api/browserOcrRaster',
                '@app/platform/browser-api/browserPageOpsWorkerClient',
                '@app/platform/browser-api/loadBrowserPdfjsDocument',
                '@app/platform/browserDocumentStore',
                '@app/platform/browser/browserStorePort',
            ]) {
                vi.doUnmock(path);
            }
        }
    });

    it('P0-1: discards appended OCR tail when canceled during cleanup awaits and preserves file length and manifest for subsequent Save/OCR', async () => {
        vi.resetModules();
        vi.stubGlobal('Worker', function Worker() {});
        vi.stubGlobal('caches', {open: () => Promise.resolve({match: () => Promise.resolve(undefined)})});

        const {BrowserDocumentStore} = await import('@app/platform/browser/browserDocumentRepository');
        const {browserPublication} = await import('@app/platform/browser/browserPublication');
        const {createMemoryStorePort} = await import('@app/platform/browser/browserStorePort');
        const port = createMemoryStorePort();
        const store = {port, publication: browserPublication};
        const repo = new BrowserDocumentStore();
        vi.spyOn(repo, 'stores').mockResolvedValue({durable: store, memory: store});

        const baseBytes = new TextEncoder().encode('%PDF-1.7\noriginal-body\n%%EOF\n');
        const sourceRef = await repo.createStoredDocument('abort-cleanup.pdf', baseBytes, {
            mimeType: 'application/pdf',
            kind: 'working',
        });
        const entry = repo.openEntries().find((candidate) => candidate.ref === sourceRef)!;
        const manifestPath = entry.doc!.path('manifest.json');
        const currentFilePath = entry.doc!.path(entry.doc!.snapshot().current!.file);
        const manifestBefore = new TextDecoder().decode(await port.read(manifestPath));
        const lengthBefore = (await port.open(currentFilePath)).size();

        const enteredDestroy = Promise.withResolvers<void>();
        const releaseDestroy = Promise.withResolvers<void>();
        let destroyPauseArmed = true;

        vi.doMock('@app/platform/browserDocumentStore', () => ({browserDocumentStore: repo}));
        vi.doMock('@app/platform/browser-api/browserOcrEngineClient', () => ({
            resolveBrowserOcrLanes: () => ({lanes: 1, preprocessLanes: 0}),
            preprocessBrowserOcrRaster: vi.fn(),
            runBrowserOcrEngine: vi.fn(async () => ({
                passes: [
                    {
                        stderr: '',
                        outputs: [engineHocr('hello')],
                    },
                ],
            })),
        }));
        vi.doMock('@app/platform/browser-api/browserOcrModels', () => ({
            canStoreBrowserOcrModels: () => true,
            hasCachedOcrModel: vi.fn(async () => true),
            ensureBrowserOcrModel: vi.fn(async () => undefined),
            readCachedOcrModel: vi.fn(async () => new Uint8Array([1])),
        }));
        vi.doMock('@app/platform/browser-api/browserOcrRaster', () => ({
            BROWSER_OCR_ANNOTATION_MODE: 1,
            getBrowserOcrRasterSize: () => ({width: 100, height: 100}),
            readPageSourceDpi: () => 150,
            renderBrowserOcrRaster: vi.fn(async () => ({image: new Uint8Array([80, 54, 10, 49, 32, 49, 10, 50, 53, 53, 10, 0, 0, 0])})),
        }));
        vi.doMock('@app/platform/browser-api/browserPageOpsWorkerClient', () => ({
            runBrowserPageOpsWorkerRequest: vi.fn(async () => ({
                format: 'evb-pdf-ocr-text-visibility',
                schemaVersion: 3,
                pages: [],
            })),
        }));
        vi.doMock('@app/platform/browser-api/loadBrowserPdfjsDocument', () => ({
            loadBrowserPdfjsDocument: vi.fn(async () => ({
                getPage: vi.fn(async () => ({
                    getTextContent: async () => ({items: []}),
                    getViewport: () => ({width: 612, height: 792, userUnit: 1}),
                    getOperatorList: async () => ({fnArray: [], argsArray: []}),
                    cleanup: () => undefined,
                })),
                loadingTask: {
                    destroy: vi.fn(async () => {
                        if (destroyPauseArmed) {
                            destroyPauseArmed = false;
                            enteredDestroy.resolve();
                            await releaseDestroy.promise;
                        }
                    }),
                },
            })),
        }));
        vi.doMock('@app/platform/browser/browserStorePort', async (importOriginal) => {
            const actual = await importOriginal<typeof import('@app/platform/browser/browserStorePort')>();
            return {
                ...actual,
                appendPdfMutationsToStoreFile: vi.fn(
                    async (file: {writeAt(offset: number, bytes: Uint8Array): Promise<void>}, base: number) => {
                        const tail = new TextEncoder().encode('\n%ocr-incremental-tail\n%%EOF\n');
                        await file.writeAt(base, tail);
                        return {
                            pageCount: 1,
                            length: base + tail.byteLength,
                            identityBindings: [],
                            sha256: 'a'.repeat(64),
                        };
                    },
                ),
            };
        });

        let stop: (() => void) | undefined;
        let stop2: (() => void) | undefined;
        let activeReq1: ReturnType<typeof requireRequestId> | undefined;
        let completed1Promise: Promise<import('@contracts/electronApiOcr').IOcrCompleteResult> | undefined;
        let completed2Promise: Promise<import('@contracts/electronApiOcr').IOcrCompleteResult> | undefined;
        let capabilityRef: typeof import('@app/platform/browser-api/browserOcrCapability').browserOcrCapability | undefined;
        try {
            const {browserOcrCapability, commitBrowserOcrResult} = await import('@app/platform/browser-api/browserOcrCapability');
            capabilityRef = browserOcrCapability;
            const completed = Promise.withResolvers<import('@contracts/electronApiOcr').IOcrCompleteResult>();
            completed1Promise = completed.promise;
            stop = browserOcrCapability.onComplete((result) => completed.resolve(result));
            const req1 = requireRequestId('ocr-abort-cleanup-1');
            activeReq1 = req1;
            const started = await browserOcrCapability.createSearchablePdf(
                sourceRef,
                [{pageNumber: requirePageNumber(1), languages: ['eng']}],
                req1,
                {renderDpi: 150, supersessionPolicy: 'replace-all', replaceAllAcknowledged: true},
            );
            expect(started.started).toBe(true);

            // Wait until stageAppend has written the tail and browserOcrJob is awaiting cleanup (pdf.loadingTask.destroy).
            await enteredDestroy.promise;
            expect(await (await port.open(currentFilePath)).size()).toBeGreaterThan(await lengthBefore);

            // Cancel during cleanup await, then let cleanup finish.
            await expect(browserOcrCapability.cancel(req1)).resolves.toEqual({canceled: true});
            releaseDestroy.resolve();

            const terminal = await completed.promise;
            stop();
            stop = undefined;
            completed1Promise = undefined;
            activeReq1 = undefined;
            expect(terminal.success).toBe(false);
            expect(terminal.errors).toEqual(['OCR was canceled']);

            // The uncommitted tail MUST have been discarded and truncated back to the exact base length.
            expect(await (await port.open(currentFilePath)).size()).toBe(await lengthBefore);
            expect(new TextDecoder().decode(await port.read(manifestPath))).toBe(manifestBefore);

            // Next OCR on the same document must succeed and commit cleanly.
            const completed2 = Promise.withResolvers<import('@contracts/electronApiOcr').IOcrCompleteResult>();
            completed2Promise = completed2.promise;
            stop2 = browserOcrCapability.onComplete((result) => completed2.resolve(result));
            const req2 = requireRequestId('ocr-abort-cleanup-2');
            const started2 = await browserOcrCapability.createSearchablePdf(
                sourceRef,
                [{pageNumber: requirePageNumber(1), languages: ['eng']}],
                req2,
                {renderDpi: 150, supersessionPolicy: 'replace-all', replaceAllAcknowledged: true},
            );
            expect(started2.started).toBe(true);
            const terminal2 = await completed2.promise;
            stop2();
            stop2 = undefined;
            completed2Promise = undefined;
            expect(terminal2.success).toBe(true);
            if (!terminal2.success) {
                throw new Error('expected second OCR to succeed');
            }
            await expect(commitBrowserOcrResult(sourceRef, terminal2.pdfPath, terminal2.sourceDocumentRevisionToken)).resolves.toBe(true);
            await expect(
                browserOcrCapability.acknowledgeResultFile(req2, terminal2.pdfPath, sourceRef, terminal2.sourceDocumentRevisionToken),
            ).resolves.toEqual({
                cleaned: true,
            });
            expect(await (await port.open(currentFilePath)).size()).toBeGreaterThan(await lengthBefore);
        } finally {
            releaseDestroy.resolve();
            if (activeReq1 && capabilityRef) {
                await capabilityRef.cancel(activeReq1).catch(() => undefined);
            }
            await completed1Promise?.catch(() => undefined);
            await completed2Promise?.catch(() => undefined);
            stop?.();
            stop2?.();
            vi.unstubAllGlobals();
            for (const path of [
                '@app/platform/browserDocumentStore',
                '@app/platform/browser-api/browserOcrEngineClient',
                '@app/platform/browser-api/browserOcrModels',
                '@app/platform/browser-api/browserOcrRaster',
                '@app/platform/browser-api/browserPageOpsWorkerClient',
                '@app/platform/browser-api/loadBrowserPdfjsDocument',
                '@app/platform/browser/browserStorePort',
            ]) {
                vi.doUnmock(path);
            }
        }
    });

    it('P0-1: refuses a second concurrent OCR request on the same document through apply and acknowledgement without disturbing the active job', async () => {
        vi.resetModules();
        vi.stubGlobal('Worker', function Worker() {});
        vi.stubGlobal('caches', {open: () => Promise.resolve({match: () => Promise.resolve(undefined)})});

        const releaseJobA = Promise.withResolvers<void>();
        const jobAStarted = Promise.withResolvers<void>();
        const discardStarted = Promise.withResolvers<void>();
        const releaseDiscard = Promise.withResolvers<void>();
        let pauseNextDiscard = false;
        const commitAppend = vi.fn(async () => undefined);
        const discardAppend = vi.fn(async () => {
            if (pauseNextDiscard) {
                pauseNextDiscard = false;
                discardStarted.resolve();
                await releaseDiscard.promise;
            }
        });
        let leaseCounter = 0;

        vi.doMock('@app/platform/browserDocumentStore', () => ({
            browserDocumentStore: {
                commitAppend,
                discardAppend,
            },
        }));
        vi.doMock('@app/platform/browser-api/browserOcrModels', () => ({
            canStoreBrowserOcrModels: () => true,
            hasCachedOcrModel: vi.fn(async () => true),
        }));
        vi.doMock('@app/platform/browser-api/browserOcrJob', () => ({
            runBrowserOcrJob: vi.fn(async () => {
                const lease = `lease-${++leaseCounter}`;
                if (leaseCounter === 1) {
                    jobAStarted.resolve();
                    await releaseJobA.promise;
                }
                return {
                    kind: 'written' as const,
                    lease,
                    length: 150,
                    sha256: 'b'.repeat(64),
                    sourceRevisionToken: 'drt1:browser:doc:1',
                    errors: [],
                    diagnostics: [],
                };
            }),
        }));

        let stopA: (() => void) | undefined;
        let stopE: (() => void) | undefined;
        let pendingA: Promise<import('@contracts/electronApiOcr').IOcrCompleteResult> | undefined;
        let pendingE: Promise<import('@contracts/electronApiOcr').IOcrCompleteResult> | undefined;
        let pendingAck: Promise<unknown> | undefined;
        try {
            const {browserOcrCapability, commitBrowserOcrResult} = await import('@app/platform/browser-api/browserOcrCapability');
            const docRef = requireDocumentRef('browser://documents/concurrent-doc/in.pdf');
            const page = [{pageNumber: requirePageNumber(1), languages: ['eng']}];

            const completedA = Promise.withResolvers<import('@contracts/electronApiOcr').IOcrCompleteResult>();
            pendingA = completedA.promise;
            stopA = browserOcrCapability.onComplete((result) => {
                if (result.requestId === 'ocr-doc-a') {
                    completedA.resolve(result);
                }
            });

            const startA = await browserOcrCapability.createSearchablePdf(docRef, page, requireRequestId('ocr-doc-a'));
            expect(startA.started).toBe(true);
            await jobAStarted.promise;

            // Concurrent request on the same document while Job A is running MUST be refused.
            const startB = await browserOcrCapability.createSearchablePdf(docRef, page, requireRequestId('ocr-doc-b'));
            expect(startB.started).toBe(false);
            expect(startB.errorEnvelope?.code).toBe('OCR_QUEUE_BACKPRESSURE');
            expect(startB.errorEnvelope?.retryable).toBe(true);

            // Let Job A finish staging its result.
            releaseJobA.resolve();
            const terminalA = await completedA.promise;
            stopA();
            stopA = undefined;
            pendingA = undefined;
            expect(terminalA.success).toBe(true);
            if (!terminalA.success) {
                throw new Error('expected Job A to succeed');
            }

            // Before apply/ack, a second request on the same document MUST still be refused.
            const startC = await browserOcrCapability.createSearchablePdf(docRef, page, requireRequestId('ocr-doc-c'));
            expect(startC.started).toBe(false);
            expect(startC.errorEnvelope?.code).toBe('OCR_QUEUE_BACKPRESSURE');

            // Job A's apply must still commit Job A's exact lease undisturbed.
            await expect(commitBrowserOcrResult(docRef, terminalA.pdfPath, terminalA.sourceDocumentRevisionToken)).resolves.toBe(true);
            expect(commitAppend).toHaveBeenCalledWith(docRef, terminalA.sourceDocumentRevisionToken, 'lease-1');

            // Before acknowledgement, a second request is still refused.
            const startD = await browserOcrCapability.createSearchablePdf(docRef, page, requireRequestId('ocr-doc-d'));
            expect(startD.started).toBe(false);

            // While acknowledgement's discardAppend is still in flight, same-document requests remain refused
            // and a duplicate acknowledgeResultFile returns cleaned: false.
            pauseNextDiscard = true;
            const ackPromise = browserOcrCapability.acknowledgeResultFile(
                requireRequestId('ocr-doc-a'),
                terminalA.pdfPath,
                docRef,
                terminalA.sourceDocumentRevisionToken,
            );
            pendingAck = ackPromise;
            await discardStarted.promise;
            const startDuringDiscard = await browserOcrCapability.createSearchablePdf(
                docRef,
                page,
                requireRequestId('ocr-doc-during-discard'),
            );
            expect(startDuringDiscard.started).toBe(false);
            expect(startDuringDiscard.errorEnvelope?.code).toBe('OCR_QUEUE_BACKPRESSURE');
            await expect(
                browserOcrCapability.acknowledgeResultFile(
                    requireRequestId('ocr-doc-a'),
                    terminalA.pdfPath,
                    docRef,
                    terminalA.sourceDocumentRevisionToken,
                ),
            ).resolves.toEqual({cleaned: false});

            // Once discardAppend settles, acknowledgement completes and frees the document for the next OCR job.
            releaseDiscard.resolve();
            await expect(ackPromise).resolves.toEqual({cleaned: true});
            pendingAck = undefined;
            const completedE = Promise.withResolvers<import('@contracts/electronApiOcr').IOcrCompleteResult>();
            pendingE = completedE.promise;
            stopE = browserOcrCapability.onComplete((result) => {
                if (result.requestId === 'ocr-doc-e') {
                    completedE.resolve(result);
                }
            });
            const startE = await browserOcrCapability.createSearchablePdf(docRef, page, requireRequestId('ocr-doc-e'));
            expect(startE.started).toBe(true);
            const terminalE = await completedE.promise;
            stopE();
            stopE = undefined;
            pendingE = undefined;
            expect(terminalE.success).toBe(true);
            if (!terminalE.success) {
                throw new Error('expected Job E to succeed');
            }
            // A delayed apply from acknowledged Job A MUST NOT commit Job E's staged lease on the same revision.
            await expect(commitBrowserOcrResult(docRef, terminalA.pdfPath, terminalA.sourceDocumentRevisionToken)).rejects.toThrow(
                'The OCR result does not belong to this document',
            );
            expect(commitAppend).toHaveBeenCalledTimes(1);
            // Job E's own receipt commits Job E's lease cleanly.
            await expect(commitBrowserOcrResult(docRef, terminalE.pdfPath, terminalE.sourceDocumentRevisionToken)).resolves.toBe(true);
            expect(commitAppend).toHaveBeenLastCalledWith(docRef, terminalE.sourceDocumentRevisionToken, 'lease-2');
            await browserOcrCapability.acknowledgeResultFile(
                requireRequestId('ocr-doc-e'),
                terminalE.pdfPath,
                docRef,
                terminalE.sourceDocumentRevisionToken,
            );
        } finally {
            releaseJobA.resolve();
            releaseDiscard.resolve();
            await pendingA?.catch(() => undefined);
            await pendingAck?.catch(() => undefined);
            await pendingE?.catch(() => undefined);
            stopA?.();
            stopE?.();
            vi.unstubAllGlobals();
            for (const path of [
                '@app/platform/browserDocumentStore',
                '@app/platform/browser-api/browserOcrModels',
                '@app/platform/browser-api/browserOcrJob',
            ]) {
                vi.doUnmock(path);
            }
        }
    });

    it('P0-3: completes ordinary no-OPFS/quota jobs via memory fallback, but fails job-fatally and drains sibling lanes when aggregate memory ceiling is exceeded', async () => {
        vi.resetModules();
        const {createBrowserOcrCheckpointStore, getBrowserOcrMemoryFallbackBytes} =
            await import('@app/platform/browser-api/browserOcrCheckpoints');
        const {recognizeOcrPages} = await import('@ocr-core/recognizeOcrPages');

        // A page's checkpoint holds its serialized layer and record: about 255 bytes and its word.
        const wordOf = (size: number) => 'x'.repeat(size);

        // (a) Ordinary OPFS-unavailable job still succeeds cleanly via memory fallback.
        const noOpfsStore = await createBrowserOcrCheckpointStore(null, 'ordinary-no-opfs');
        expect(noOpfsStore.storageKind).toBe('memory');
        const ordinaryResult = await recognizeOcrPages({
            pages: [
                {pageNumber: 1, languages: ['eng']},
                {pageNumber: 2, languages: ['eng']},
            ],
            extractionDpi: 150,
            sourceDpiByPage: new Map(),
            options: {},
            lanes: 2,
            signal: new AbortController().signal,
            renderPage: async () => ({image: new Uint8Array([1]), width: 10, height: 10}),
            runEngine: async () => ({passes: [{stderr: '', outputs: [engineHocr('ok')]}]}),
            prepareEarlyPrintModels: async () => undefined,
            readModel: async () => new Uint8Array([1]),
            acceptPage: (page) => noOpfsStore.stagePage(page),
        });
        expect([...ordinaryResult.acceptedPages].sort()).toEqual([1, 2]);
        expect(ordinaryResult.errors.items).toEqual([]);
        expect(noOpfsStore.getPageCount()).toBe(2);
        await noOpfsStore.cleanup();

        // (b) Two concurrent jobs competing for the same aggregate memory fallback ceiling:
        // Job 1 holds part of the ceiling; Job 2 stages a small page first, then breaches the ceiling
        // on page 3 while page 2 is still in-flight on the sibling lane.
        const ceilingBytes = 1_000;
        const job1Store = await createBrowserOcrCheckpointStore(null, 'concurrent-job-1', {maxMemoryFallbackBytes: ceilingBytes});
        const job2Store = await createBrowserOcrCheckpointStore(null, 'concurrent-job-2', {maxMemoryFallbackBytes: ceilingBytes});
        const siblingStarted = Promise.withResolvers<void>();
        const releaseSibling = Promise.withResolvers<void>();
        const events: string[] = [];
        let siblingSawAbort = false;
        let job2Promise: Promise<unknown> | undefined;
        try {
            await job1Store.stagePage(recognizedPage(1, wordOf(300)));
            const job1Bytes = getBrowserOcrMemoryFallbackBytes();
            expect(job1Bytes).toBeGreaterThanOrEqual(500);

            let job2BytesAfterPage1 = 0;
            job2Promise = recognizeOcrPages({
                pages: [
                    {pageNumber: 1, languages: ['eng']},
                    {pageNumber: 2, languages: ['eng']},
                    {pageNumber: 3, languages: ['eng']},
                ],
                extractionDpi: 150,
                sourceDpiByPage: new Map(),
                options: {},
                lanes: 2,
                signal: new AbortController().signal,
                renderPage: async (pageNumber, _dpi, pageSignal) => {
                    if (pageNumber === 2) {
                        siblingStarted.resolve();
                        pageSignal.addEventListener(
                            'abort',
                            () => {
                                siblingSawAbort = true;
                                events.push('sibling-aborted');
                            },
                            {once: true},
                        );
                        await releaseSibling.promise;
                        events.push('sibling-drained');
                        pageSignal.throwIfAborted();
                    }
                    return {image: new Uint8Array([pageNumber]), width: 10, height: 10};
                },
                runEngine: async (req) => {
                    const pageNumber = req.image[0]!;
                    if (pageNumber === 1) {
                        return {passes: [{stderr: '', outputs: [engineHocr('ok')]}]};
                    }
                    // Ensure sibling lane is actively in flight before page 3 breaches the ceiling.
                    await siblingStarted.promise;
                    return {passes: [{stderr: '', outputs: [engineHocr(wordOf(300))]}]};
                },
                prepareEarlyPrintModels: async () => undefined,
                readModel: async () => new Uint8Array([1]),
                acceptPage: async (page) => {
                    await job2Store.stagePage(page);
                    if (page.pageNumber === 1) {
                        job2BytesAfterPage1 = getBrowserOcrMemoryFallbackBytes();
                    }
                },
            }).finally(async () => {
                events.push('cleanup-start');
                await job2Store.cleanup();
            });

            // Wait for sibling lane to observe fatal cancellation, then allow sibling lane to finish draining.
            await vi.waitFor(() => expect(siblingSawAbort).toBe(true));
            expect(job2BytesAfterPage1).toBeGreaterThan(job1Bytes);
            expect(events).not.toContain('cleanup-start');
            releaseSibling.resolve();

            await expect(job2Promise).rejects.toThrow(/storage|memory|checkpoint/iu);
            expect(events).toEqual(['sibling-aborted', 'sibling-drained', 'cleanup-start']);
            // Job 2 must clear its staged page and release its charge while Job 1's charge remains intact.
            expect(job2Store.getPageCount()).toBe(0);
            expect(getBrowserOcrMemoryFallbackBytes()).toBe(job1Bytes);

            // Once Job 1 cleans up too, reserved bytes are completely freed.
            await job1Store.cleanup();
            expect(getBrowserOcrMemoryFallbackBytes()).toBe(0);
        } finally {
            releaseSibling.resolve();
            await job2Promise?.catch(() => undefined);
            await job2Store.cleanup();
            await job1Store.cleanup();
        }

        // Verify consume: true keeps each chunk's memory charge live until the caller finishes its async append,
        // frees both OPFS quota files and memory fallback bytes chunk-by-chunk, and releases on early iterator close.
        const mixedOpfs = createFakeOpfsPort();
        let mixedWrites = 0;
        mixedOpfs.writeAtomic = async (path, bytes) => {
            mixedWrites += 1;
            // meta.json (1) + page-1.layer.json (2) + page-1.json (3) succeed in OPFS; page 2 hits quota into memory.
            if (mixedWrites > 3) {
                throw new DOMException('Quota exceeded', 'QuotaExceededError');
            }
            mixedOpfs.files.set(path, bytes.slice());
        };
        const mixedStore = await createBrowserOcrCheckpointStore(mixedOpfs, 'consume-drain', {maxMemoryFallbackBytes: ceilingBytes});
        try {
            await mixedStore.stagePage(recognizedPage(1, wordOf(200)));
            await mixedStore.stagePage(recognizedPage(2, wordOf(300)));
            const reservedBeforeConsume = getBrowserOcrMemoryFallbackBytes();
            expect(reservedBeforeConsume).toBeGreaterThanOrEqual(300);
            expect(mixedOpfs.files.has('ocr-checkpoints/consume-drain/page-1.layer.json')).toBe(true);

            const observedDuringYield: Array<{pages: number[]; memBytes: number; opfsHasPage1: boolean}> = [];
            for await (const chunk of mixedStore.iterateChunks({maxPages: 1, consume: true})) {
                observedDuringYield.push({
                    pages: chunk.pageNumbers,
                    memBytes: getBrowserOcrMemoryFallbackBytes(),
                    opfsHasPage1: mixedOpfs.files.has('ocr-checkpoints/consume-drain/page-1.layer.json'),
                });
            }
            // Chunk 1 (OPFS) deletes page-1.layer.json right after read (before yield) so OPFS quota is freed
            // before the first append writes, while Chunk 2 (memory) keeps memory bytes charged during yield
            // until the consumer's append settles.
            expect(observedDuringYield).toEqual([
                {pages: [1], memBytes: reservedBeforeConsume, opfsHasPage1: false},
                {pages: [2], memBytes: reservedBeforeConsume, opfsHasPage1: false},
            ]);
            expect(getBrowserOcrMemoryFallbackBytes()).toBe(0);
        } finally {
            await mixedStore.cleanup();
        }

        // Breaking out of iterateChunks({consume: true}) early must still release the yielded chunk's memory bytes.
        const earlyCloseStore = await createBrowserOcrCheckpointStore(null, 'early-close', {maxMemoryFallbackBytes: ceilingBytes});
        try {
            await earlyCloseStore.stagePage(recognizedPage(1, wordOf(200)));
            await earlyCloseStore.stagePage(recognizedPage(2, wordOf(200)));
            const initialTwoPagesBytes = getBrowserOcrMemoryFallbackBytes();
            for await (const _chunk of earlyCloseStore.iterateChunks({maxPages: 1, consume: true})) {
                break;
            }
            expect(getBrowserOcrMemoryFallbackBytes()).toBeLessThan(initialTwoPagesBytes);
            expect(earlyCloseStore.getPageCount()).toBe(1);
        } finally {
            await earlyCloseStore.cleanup();
        }
        expect(getBrowserOcrMemoryFallbackBytes()).toBe(0);

        // Fatal error must also cancel sibling early-print model preparation via laneSignal.
        let earlyPrintSignalAborted = false;
        const earlyPrintStarted = Promise.withResolvers<void>();
        const releaseEarlyPrint = Promise.withResolvers<void>();
        const longSHocr = engineHocr('feftum', 20);
        const {OcrFatalJobError} = await import('@ocr-core/recognizeOcrPages');
        let fatalEarlyPrintPromise: Promise<unknown> | undefined;
        try {
            fatalEarlyPrintPromise = recognizeOcrPages({
                pages: [
                    {pageNumber: 1, languages: ['lat']},
                    {pageNumber: 2, languages: ['eng']},
                ],
                extractionDpi: 150,
                sourceDpiByPage: new Map(),
                options: {},
                lanes: 2,
                signal: new AbortController().signal,
                renderPage: async () => ({image: new Uint8Array([1]), width: 10, height: 10}),
                runEngine: async (req) => ({
                    passes: [{stderr: '', outputs: [req.passes[0]!.models.includes('lat') ? longSHocr : engineHocr('ok')]}],
                }),
                prepareEarlyPrintModels: async (_codes, earlySignal) => {
                    earlyPrintStarted.resolve();
                    earlySignal?.addEventListener(
                        'abort',
                        () => {
                            earlyPrintSignalAborted = true;
                        },
                        {once: true},
                    );
                    await releaseEarlyPrint.promise;
                    earlySignal?.throwIfAborted();
                },
                readModel: async () => new Uint8Array([1]),
                acceptPage: async (page) => {
                    if (page.pageNumber === 2) {
                        await earlyPrintStarted.promise;
                        throw new OcrFatalJobError('checkpoint ceiling exceeded', {code: 'OCR_DOCUMENT_TOO_LARGE'});
                    }
                },
            });
            await vi.waitFor(() => expect(earlyPrintSignalAborted).toBe(true));
            releaseEarlyPrint.resolve();
            await expect(fatalEarlyPrintPromise).rejects.toThrow('checkpoint ceiling exceeded');
        } finally {
            releaseEarlyPrint.resolve();
            await fatalEarlyPrintPromise?.catch(() => undefined);
        }
    });

    it('P0-3: surfaces OCR_DOCUMENT_TOO_LARGE and leaves document manifest untouched when memory fallback ceiling is exceeded through browserOcrCapability', async () => {
        vi.resetModules();
        vi.stubGlobal('Worker', function Worker() {});
        vi.stubGlobal('caches', {open: () => Promise.resolve({match: () => Promise.resolve(undefined)})});

        const stageAppend = vi.fn();
        vi.doMock('@app/platform/browserDocumentStore', () => ({
            browserDocumentStore: {
                stores: async () => ({durable: null, memory: null}),
                getDocumentRevision: async () => ({token: 'drt1:browser:doc:1'}),
                readableBlob: async () => new Blob([new Uint8Array(100)]),
                stageAppend,
                discardAppend: vi.fn(async () => undefined),
            },
        }));
        vi.doMock('@app/platform/browser-api/browserOcrCheckpoints', async (importOriginal) => {
            const actual = await importOriginal<typeof import('@app/platform/browser-api/browserOcrCheckpoints')>();
            return {
                ...actual,
                createBrowserOcrCheckpointStore: (port: Parameters<typeof actual.createBrowserOcrCheckpointStore>[0], jobId?: string) =>
                    actual.createBrowserOcrCheckpointStore(port, jobId, {maxMemoryFallbackBytes: 400}),
            };
        });
        vi.doMock('@app/platform/browser-api/browserOcrEngineClient', () => ({
            resolveBrowserOcrLanes: () => ({lanes: 2, preprocessLanes: 0}),
            preprocessBrowserOcrRaster: vi.fn(),
            runBrowserOcrEngine: vi.fn(async () => ({passes: [{stderr: '', outputs: [engineHocr('x'.repeat(500))]}]})),
        }));
        vi.doMock('@app/platform/browser-api/browserOcrModels', () => ({
            canStoreBrowserOcrModels: () => true,
            hasCachedOcrModel: vi.fn(async () => true),
            ensureBrowserOcrModel: vi.fn(async () => undefined),
            readCachedOcrModel: vi.fn(async () => new Uint8Array([1])),
        }));
        vi.doMock('@app/platform/browser-api/browserOcrRaster', () => ({
            BROWSER_OCR_ANNOTATION_MODE: 1,
            getBrowserOcrRasterSize: () => ({width: 100, height: 100}),
            readPageSourceDpi: () => 150,
            renderBrowserOcrRaster: vi.fn(async () => ({image: new Uint8Array([80, 54, 10, 49, 32, 49, 10, 50, 53, 53, 10, 0, 0, 0])})),
        }));
        vi.doMock('@app/platform/browser-api/browserPageOpsWorkerClient', () => ({
            runBrowserPageOpsWorkerRequest: vi.fn(async () => ({
                format: 'evb-pdf-ocr-text-visibility',
                schemaVersion: 3,
                pages: [],
            })),
        }));
        vi.doMock('@app/platform/browser-api/loadBrowserPdfjsDocument', () => ({
            loadBrowserPdfjsDocument: vi.fn(async () => ({
                getPage: vi.fn(async () => ({
                    getTextContent: async () => ({items: []}),
                    getViewport: () => ({width: 612, height: 792, userUnit: 1}),
                    getOperatorList: async () => ({fnArray: [], argsArray: []}),
                    cleanup: () => undefined,
                })),
                loadingTask: {destroy: vi.fn(async () => undefined)},
            })),
        }));

        try {
            const {browserOcrCapability} = await import('@app/platform/browser-api/browserOcrCapability');
            const {getBrowserOcrMemoryFallbackBytes} = await import('@app/platform/browser-api/browserOcrCheckpoints');
            const completed = Promise.withResolvers<import('@contracts/electronApiOcr').IOcrCompleteResult>();
            const stop = browserOcrCapability.onComplete((result) => completed.resolve(result));

            const started = await browserOcrCapability.createSearchablePdf(
                requireDocumentRef('browser://documents/ceiling-doc/in.pdf'),
                [
                    {pageNumber: requirePageNumber(1), languages: ['eng']},
                    {pageNumber: requirePageNumber(2), languages: ['eng']},
                ],
                requireRequestId('ocr-ceiling-1'),
                {renderDpi: 150, supersessionPolicy: 'replace-all', replaceAllAcknowledged: true},
            );
            expect(started.started).toBe(true);
            const terminal = await completed.promise;
            stop();

            expect(terminal.success).toBe(false);
            expect(terminal.errorEnvelope?.code).toBe('OCR_DOCUMENT_TOO_LARGE');
            expect(terminal.errors[0]).toMatch(/storage quota.*memory/iu);
            expect(stageAppend).not.toHaveBeenCalled();
            expect(getBrowserOcrMemoryFallbackBytes()).toBe(0);
        } finally {
            vi.unstubAllGlobals();
            for (const path of [
                '@app/platform/browserDocumentStore',
                '@app/platform/browser-api/browserOcrCheckpoints',
                '@app/platform/browser-api/browserOcrEngineClient',
                '@app/platform/browser-api/browserOcrModels',
                '@app/platform/browser-api/browserOcrRaster',
                '@app/platform/browser-api/browserPageOpsWorkerClient',
                '@app/platform/browser-api/loadBrowserPdfjsDocument',
            ]) {
                vi.doUnmock(path);
            }
        }
    });

    it('O-8: recycles browser OCR workers cleanly between pages once retained WASM linear memory exceeds the tier cap', async () => {
        vi.resetModules();
        const MIB = 1024 * 1024;
        const spawned: Array<{
            terminated: boolean;
            listeners: Map<string, Set<(event: unknown) => void>>;
            messages: number;
        }> = [];
        const reportedBytesQueue = [256 * MIB, 400 * MIB, 200 * MIB];

        class FakeOcrWorker {
            public readonly record: (typeof spawned)[number];
            public constructor() {
                this.record = {
                    terminated: false,
                    listeners: new Map(),
                    messages: 0,
                };
                spawned.push(this.record);
            }
            public addEventListener(type: string, listener: (event: unknown) => void) {
                const set = this.record.listeners.get(type) ?? new Set();
                set.add(listener);
                this.record.listeners.set(type, set);
            }
            public removeEventListener(type: string, listener: (event: unknown) => void) {
                this.record.listeners.get(type)?.delete(listener);
            }
            public postMessage(message: {id: number; type: string}) {
                this.record.messages += 1;
                const wasmMemoryBytes = reportedBytesQueue.shift() ?? 0;
                queueMicrotask(() => {
                    for (const listener of this.record.listeners.get('message') ?? []) {
                        listener({
                            data: {
                                id: message.id,
                                ok: true,
                                type: message.type,
                                wasmMemoryBytes,
                                data: {
                                    passes: [{stderr: '', outputs: [new Uint8Array([37, 80, 68, 70, 45])]}],
                                },
                            },
                        });
                    }
                });
            }
            public terminate() {
                this.record.terminated = true;
            }
        }

        vi.stubGlobal('Worker', FakeOcrWorker);
        vi.stubGlobal('navigator', {deviceMemory: 4, hardwareConcurrency: 4});
        try {
            const {
                BROWSER_OCR_WASM_HEAP_RECYCLE_BYTES_DEFAULT,
                BROWSER_OCR_WASM_HEAP_RECYCLE_BYTES_LOW_MEMORY,
                BROWSER_OCR_WASM_HEAP_RECYCLE_BYTES_MOBILE,
                resolveBrowserOcrWasmHeapRecycleBytes,
                runBrowserOcrEngine,
            } = await import('@app/platform/browser-api/browserOcrEngineClient');

            expect(resolveBrowserOcrWasmHeapRecycleBytes({mobile: true})).toBe(BROWSER_OCR_WASM_HEAP_RECYCLE_BYTES_MOBILE);
            expect(resolveBrowserOcrWasmHeapRecycleBytes({deviceMemory: 4})).toBe(BROWSER_OCR_WASM_HEAP_RECYCLE_BYTES_LOW_MEMORY);
            expect(resolveBrowserOcrWasmHeapRecycleBytes({lowMemory: true, deviceMemory: 8})).toBe(
                BROWSER_OCR_WASM_HEAP_RECYCLE_BYTES_LOW_MEMORY,
            );
            expect(resolveBrowserOcrWasmHeapRecycleBytes({deviceMemory: 8})).toBe(BROWSER_OCR_WASM_HEAP_RECYCLE_BYTES_DEFAULT);
            expect(resolveBrowserOcrWasmHeapRecycleBytes()).toBe(BROWSER_OCR_WASM_HEAP_RECYCLE_BYTES_LOW_MEMORY);

            const makePayload = () => ({
                image: new Uint8Array([80, 53, 10, 49, 32, 49, 10, 50, 53, 53, 10, 0]),
                passes: [createTesseractPassPlan({outputBase: '/work/out', languages: ['eng'], dpi: 300})],
            });

            // Page 1 (256 MiB <= 384 MiB cap): succeeds and keeps worker 1 warm.
            const page1 = await runBrowserOcrEngine(makePayload(), new AbortController().signal);
            expect(page1.passes).toHaveLength(1);
            expect(spawned).toHaveLength(1);
            expect(spawned[0]!.terminated).toBe(false);

            // An uncorrelated frame with an oversized wasmMemoryBytes must be ignored and never recycle the idle worker.
            for (const listener of spawned[0]!.listeners.get('message') ?? []) {
                listener({
                    data: {
                        id: 999_999,
                        ok: true,
                        type: 'recognize',
                        wasmMemoryBytes: 1024 * MIB,
                        data: {passes: []},
                    },
                });
            }
            expect(spawned[0]!.terminated).toBe(false);

            // Page 2 (foldout: 400 MiB > 384 MiB cap): reuses worker 1, succeeds without aborting, then recycles worker 1 cleanly.
            const page2 = await runBrowserOcrEngine(makePayload(), new AbortController().signal);
            expect(page2.passes).toHaveLength(1);
            expect(spawned).toHaveLength(1);
            expect(spawned[0]!.messages).toBe(2);
            expect(spawned[0]!.terminated).toBe(true);

            // Page 3 (200 MiB <= 384 MiB cap): spawns a fresh worker 2 and stays warm.
            const page3 = await runBrowserOcrEngine(makePayload(), new AbortController().signal);
            expect(page3.passes).toHaveLength(1);
            expect(spawned).toHaveLength(2);
            expect(spawned[1]!.messages).toBe(1);
            expect(spawned[1]!.terminated).toBe(false);
        } finally {
            vi.unstubAllGlobals();
            vi.resetModules();
        }
    });

    it('O-11: bounds browser OCR model downloads and page probing to 2-4 concurrency while preserving exact page order and abort cancellation', async () => {
        vi.resetModules();
        const {resolveBrowserOcrPrepConcurrency} = await import('@app/platform/browser-api/browserOcrJob');
        expect(resolveBrowserOcrPrepConcurrency({mobile: true, hardwareConcurrency: 8, deviceMemory: 8})).toBe(2);
        expect(resolveBrowserOcrPrepConcurrency({lowMemory: true, hardwareConcurrency: 12, deviceMemory: 8})).toBe(2);
        expect(resolveBrowserOcrPrepConcurrency({deviceMemory: 4, hardwareConcurrency: 16})).toBe(2);
        expect(resolveBrowserOcrPrepConcurrency({deviceMemory: 8, hardwareConcurrency: 4})).toBe(2);
        expect(resolveBrowserOcrPrepConcurrency({deviceMemory: 8, hardwareConcurrency: 6})).toBe(3);
        expect(resolveBrowserOcrPrepConcurrency({deviceMemory: 8, hardwareConcurrency: 16})).toBe(4);

        // Exercise runBrowserOcrJob on a constrained 4 GiB host (concurrency = 2) with 6 models and 8 pages.
        vi.resetModules();
        vi.stubGlobal('navigator', {deviceMemory: 4, hardwareConcurrency: 16});

        let activeModels = 0;
        let peakModels = 0;
        let activeProbes = 0;
        let peakProbes = 0;
        const appendedPageOrders: number[][] = [];
        const recognizedStartOrder: number[] = [];
        const cleanedPages: number[] = [];
        let evenPageDone = new Map<number, PromiseWithResolvers<void>>();
        const resetProbeGates = () => {
            evenPageDone = new Map([2, 4, 6, 8].map((pageNumber) => [pageNumber, Promise.withResolvers<void>()] as const));
        };
        resetProbeGates();

        vi.doMock('@app/platform/browser-api/browserOcrEngineClient', () => ({
            resolveBrowserOcrLanes: () => ({lanes: 1, preprocessLanes: 0}),
            preprocessBrowserOcrRaster: vi.fn(),
            runBrowserOcrEngine: vi.fn(async () => ({
                passes: [
                    {
                        stderr: '',
                        outputs: [engineHocr('ok')],
                    },
                ],
            })),
        }));
        vi.doMock('@app/platform/browser-api/browserOcrModels', () => ({
            ensureBrowserOcrModel: vi.fn(
                async (
                    code: string,
                    opts?: {
                        signal?: AbortSignal;
                        onProgress?: (progress: {
                            languageCode: string;
                            receivedBytes: number;
                            totalBytes: number;
                            attempt: number;
                            maxAttempts: number;
                            retrying: boolean;
                        }) => void;
                    },
                ) => {
                    opts?.signal?.throwIfAborted();
                    activeModels += 1;
                    peakModels = Math.max(peakModels, activeModels);
                    try {
                        opts?.onProgress?.({
                            languageCode: code,
                            receivedBytes: 1_000_000,
                            totalBytes: 2_000_000,
                            attempt: 1,
                            maxAttempts: 3,
                            retrying: false,
                        });
                        for (let turn = 0; turn < 4; turn += 1) {
                            await Promise.resolve();
                        }
                        opts?.onProgress?.({
                            languageCode: code,
                            receivedBytes: 2_000_000,
                            totalBytes: 2_000_000,
                            attempt: 1,
                            maxAttempts: 3,
                            retrying: false,
                        });
                    } finally {
                        activeModels -= 1;
                    }
                },
            ),
            readCachedOcrModel: vi.fn(async () => new Uint8Array([1])),
        }));
        vi.doMock('@app/platform/browser-api/browserOcrRaster', () => ({
            BROWSER_OCR_ANNOTATION_MODE: 1,
            getBrowserOcrRasterSize: () => ({width: 100, height: 100}),
            readPageSourceDpi: () => 150,
            renderBrowserOcrRaster: vi.fn(async (page: {pageNumber?: number}) => {
                if (typeof page.pageNumber === 'number') {
                    recognizedStartOrder.push(page.pageNumber);
                }
                return {image: new Uint8Array([80, 54, 10, 49, 32, 49, 10, 50, 53, 53, 10, 0, 0, 0])};
            }),
        }));
        vi.doMock('@app/platform/browser-api/browserPageOpsWorkerClient', () => ({
            runBrowserPageOpsWorkerRequest: vi.fn(async () => ({
                format: 'evb-pdf-ocr-text-visibility',
                schemaVersion: 3,
                pages: [],
            })),
        }));
        vi.doMock('@app/platform/browser-api/loadBrowserPdfjsDocument', () => ({
            loadBrowserPdfjsDocument: vi.fn(async () => ({
                getPage: vi.fn(async (pageNumber: number) => ({
                    pageNumber,
                    getTextContent: async () => {
                        activeProbes += 1;
                        peakProbes = Math.max(peakProbes, activeProbes);
                        try {
                            // Deterministically finish each even page before its preceding odd page.
                            if (pageNumber % 2 === 1) {
                                await evenPageDone.get(pageNumber + 1)?.promise;
                            } else {
                                for (let turn = 0; turn < 4; turn += 1) {
                                    await Promise.resolve();
                                }
                                evenPageDone.get(pageNumber)?.resolve();
                            }
                            return {items: []};
                        } finally {
                            activeProbes -= 1;
                        }
                    },
                    getViewport: () => ({width: 612, height: 792, userUnit: 1}),
                    getOperatorList: async () => ({fnArray: [], argsArray: []}),
                    cleanup: () => {
                        cleanedPages.push(pageNumber);
                    },
                })),
                loadingTask: {destroy: vi.fn(async () => undefined)},
            })),
        }));
        vi.doMock('@app/platform/browserDocumentStore', () => ({
            browserDocumentStore: {
                stores: async () => ({durable: null, memory: null}),
                getDocumentRevision: async () => ({token: 'drt1:browser:doc:1'}),
                readableBlob: async () => new Blob([new Uint8Array(100)]),
                stageAppend: async (_ref: string, _token: string, fn: (file: unknown, base: number) => Promise<number | null>) => {
                    const length = await fn({}, 100);
                    return length === null ? null : 'lease-1';
                },
            },
        }));
        vi.doMock('@app/platform/browser/browserStorePort', () => ({
            appendPdfMutationsToStoreFile: vi.fn(
                async (_file: unknown, base: number, request: {instructions: {pages: Array<{pageNumber: number}>}}) => {
                    appendedPageOrders.push(request.instructions.pages.map((page) => page.pageNumber));
                    return {
                        pageCount: request.instructions.pages.length,
                        length: base + 50,
                        identityBindings: [],
                        sha256: 'a'.repeat(64),
                    };
                },
            ),
        }));

        try {
            const {runBrowserOcrJob} = await import('@app/platform/browser-api/browserOcrJob');
            const languages = ['eng', 'fra', 'deu', 'spa', 'ita', 'por'];
            const pages = Array.from({length: 8}, (_, index) => ({
                pageNumber: requirePageNumber(index + 1),
                languages: [languages[index % languages.length]!],
            }));

            const modelProgressEvents: Array<{code: string; receivedBytes: number; totalBytes: number}> = [];
            const outcome = await runBrowserOcrJob({
                sourceRef: requireDocumentRef('browser://documents/o11/book.pdf'),
                selection: pages,
                options: {supersessionPolicy: 'replace-all', replaceAllAcknowledged: true},
                signal: new AbortController().signal,
                emit: (progress) => {
                    if (progress.phase === 'model-prep' && progress.modelDownload) {
                        modelProgressEvents.push({
                            code: progress.modelDownload.languageCode,
                            receivedBytes: progress.modelDownload.receivedBytes,
                            totalBytes: progress.modelDownload.totalBytes,
                        });
                    }
                },
            });
            expect(outcome.kind).toBe('written');
            expect(peakModels).toBe(2);
            expect(peakProbes).toBe(2);
            // Recognition start order on a single lane directly proves exact probe queue ordering (not checkpoint sort).
            expect(recognizedStartOrder).toEqual([1, 2, 3, 4, 5, 6, 7, 8]);
            expect(appendedPageOrders).toEqual([[1, 2, 3, 4, 5, 6, 7, 8]]);
            // Concurrent multi-model progress stays focused on one model at a time with its exact totalBytes and monotonic bytes.
            expect(modelProgressEvents.length).toBeGreaterThan(2);
            const seenFinishedModels = new Set<string>();
            for (let i = 0; i < modelProgressEvents.length; i += 1) {
                const current = modelProgressEvents[i]!;
                expect(current.totalBytes).toBe(2_000_000);
                expect(seenFinishedModels.has(current.code)).toBe(false);
                if (i > 0) {
                    const prev = modelProgressEvents[i - 1]!;
                    if (prev.code === current.code) {
                        expect(current.receivedBytes).toBeGreaterThanOrEqual(prev.receivedBytes);
                    } else {
                        seenFinishedModels.add(prev.code);
                    }
                }
            }

            // Higher-tier host (8 GiB, 12 cores) scales bounded concurrency up to 4.
            vi.stubGlobal('navigator', {deviceMemory: 8, hardwareConcurrency: 12});
            peakModels = 0;
            peakProbes = 0;
            recognizedStartOrder.length = 0;
            appendedPageOrders.length = 0;
            resetProbeGates();
            const highTierOutcome = await runBrowserOcrJob({
                sourceRef: requireDocumentRef('browser://documents/o11/book.pdf'),
                selection: pages,
                options: {supersessionPolicy: 'replace-all', replaceAllAcknowledged: true},
                signal: new AbortController().signal,
                emit: () => undefined,
            });
            expect(highTierOutcome.kind).toBe('written');
            expect(peakModels).toBe(4);
            expect(peakProbes).toBe(4);
            expect(recognizedStartOrder).toEqual([1, 2, 3, 4, 5, 6, 7, 8]);
            expect(appendedPageOrders).toEqual([[1, 2, 3, 4, 5, 6, 7, 8]]);

            // P1: A hung PDF.js probe on lane 1 must not block cancellation or sibling error propagation / teardown.
            cleanedPages.length = 0;
            const destroySpy = vi.fn(async () => undefined);
            const abortController = new AbortController();
            const probedCount = {value: 0};
            const stuckPage1 = new Promise<never>(() => undefined);
            vi.doMock('@app/platform/browser-api/loadBrowserPdfjsDocument', () => ({
                loadBrowserPdfjsDocument: vi.fn(async () => ({
                    getPage: vi.fn(async (pageNumber: number) => {
                        probedCount.value += 1;
                        return {
                            pageNumber,
                            getTextContent: async () => {
                                if (pageNumber === 1) {
                                    return stuckPage1;
                                }
                                if (pageNumber === 2) {
                                    abortController.abort(new DOMException('Stopped probing', 'AbortError'));
                                }
                                return {items: []};
                            },
                            getViewport: () => ({width: 612, height: 792, userUnit: 1}),
                            getOperatorList: async () => ({fnArray: [], argsArray: []}),
                            cleanup: () => {
                                cleanedPages.push(pageNumber);
                            },
                        };
                    }),
                    loadingTask: {destroy: destroySpy},
                })),
            }));
            vi.resetModules();
            vi.stubGlobal('navigator', {deviceMemory: 4, hardwareConcurrency: 4});
            const {runBrowserOcrJob: runAbortJob} = await import('@app/platform/browser-api/browserOcrJob');
            await expect(
                runAbortJob({
                    sourceRef: requireDocumentRef('browser://documents/o11/abort.pdf'),
                    selection: pages,
                    options: {supersessionPolicy: 'replace-all', replaceAllAcknowledged: true},
                    signal: abortController.signal,
                    emit: () => undefined,
                }),
            ).rejects.toThrow('Stopped probing');
            expect(probedCount.value).toBeLessThan(pages.length);
            expect(cleanedPages.length).toBe(probedCount.value);
            expect(destroySpy).toHaveBeenCalledOnce();

            // P2: Sibling error while another lane hangs in getOperatorList must fail immediately and reach teardown.
            // (A failing operator list alone only costs its page the source DPI.)
            const destroyErrorSpy = vi.fn(async () => undefined);
            vi.doMock('@app/platform/browser-api/loadBrowserPdfjsDocument', () => ({
                loadBrowserPdfjsDocument: vi.fn(async () => ({
                    getPage: vi.fn(async (pageNumber: number) => ({
                        pageNumber,
                        getTextContent: async () => ({items: []}),
                        getViewport: () => {
                            if (pageNumber !== 1) {
                                throw new Error('Viewport exploded');
                            }
                            return {width: 612, height: 792, userUnit: 1};
                        },
                        getOperatorList: async () => new Promise<never>(() => undefined),
                        cleanup: () => undefined,
                    })),
                    loadingTask: {destroy: destroyErrorSpy},
                })),
            }));
            vi.resetModules();
            vi.stubGlobal('navigator', {deviceMemory: 4, hardwareConcurrency: 4});
            const {runBrowserOcrJob: runSiblingErrorJob} = await import('@app/platform/browser-api/browserOcrJob');
            await expect(
                runSiblingErrorJob({
                    sourceRef: requireDocumentRef('browser://documents/o11/sibling-err.pdf'),
                    selection: pages,
                    options: {supersessionPolicy: 'replace-all', replaceAllAcknowledged: true},
                    signal: new AbortController().signal,
                    emit: () => undefined,
                }),
            ).rejects.toThrow('Viewport exploded');
            expect(destroyErrorSpy).toHaveBeenCalledOnce();

            // P2: Canceling ensureBrowserOcrModel while Cache Storage lookup is pending must never start fetch(),
            // and an immediate retry must not inherit the canceled attempt's abort reason or queue behind its Web Lock.
            vi.doUnmock('@app/platform/browser-api/browserOcrModels');
            vi.resetModules();
            const cacheLookup1 = Promise.withResolvers<Response | undefined>();
            let matchCall = 0;
            const fetchSpy = vi.fn();
            vi.stubGlobal('fetch', fetchSpy);
            vi.stubGlobal('caches', {
                open: async () => ({
                    match: () => {
                        matchCall += 1;
                        return matchCall === 1 ? cacheLookup1.promise : Promise.resolve(new Response(new Uint8Array([1])));
                    },
                    put: async () => undefined,
                }),
            });
            const lockChains = new Map<string, Promise<void>>();
            vi.stubGlobal('navigator', {
                locks: {
                    request: async (name: string, _opts: unknown, callback: () => Promise<void>) => {
                        const prev = lockChains.get(name) ?? Promise.resolve();
                        const release = Promise.withResolvers<void>();
                        lockChains.set(name, release.promise);
                        await prev;
                        try {
                            return await callback();
                        } finally {
                            release.resolve();
                        }
                    },
                },
            });
            const {ensureBrowserOcrModel} = await import('@app/platform/browser-api/browserOcrModels');
            const downloadAbort = new AbortController();
            const pendingDownload = ensureBrowserOcrModel('eng', {signal: downloadAbort.signal});
            await Promise.resolve();
            downloadAbort.abort(new DOMException('Canceled before fetch', 'AbortError'));
            await expect(pendingDownload).rejects.toThrow('Canceled before fetch');
            // Immediate retry while cacheLookup1 is still unresolved must acquire the released Web Lock and succeed cleanly.
            await expect(ensureBrowserOcrModel('eng', {signal: new AbortController().signal})).resolves.toBeUndefined();
            cacheLookup1.resolve(undefined);
            for (let turn = 0; turn < 6; turn += 1) {
                await Promise.resolve();
            }
            expect(fetchSpy).not.toHaveBeenCalled();
        } finally {
            vi.unstubAllGlobals();
            for (const path of [
                '@app/platform/browser-api/browserOcrEngineClient',
                '@app/platform/browser-api/browserOcrModels',
                '@app/platform/browser-api/browserOcrRaster',
                '@app/platform/browser-api/browserPageOpsWorkerClient',
                '@app/platform/browser-api/loadBrowserPdfjsDocument',
                '@app/platform/browserDocumentStore',
                '@app/platform/browser/browserStorePort',
            ]) {
                vi.doUnmock(path);
            }
            vi.resetModules();
        }
    });
});
