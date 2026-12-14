import { afterEach, beforeAll, beforeEach, describe, expect, it, onTestFinished, vi } from 'vitest';
import { requireDocumentRef } from '@contracts/documentRef';
import { requireRequestId } from '@contracts/shared';
import { requirePageNumber } from '@contracts/pageNumbers';
import type { IScanCleanupPreviewRequest, TScanCleanupPreviewWireResult } from '@contracts/scan-cleanup/electronApiScanCleanup';
import type {
    IBrowserScanCleanupPreviewBase,
    IBrowserScanCleanupPreviewRendering,
    IRenderBrowserScanCleanupPreviewInput,
} from '@app/platform/browser-api/browserScanCleanupJob';
import { cast } from '@tests/helpers/cast';
import { isRecord } from '@contracts/runtimeGuards';
import type { IOcrSearchablePdfOptions, TOcrSearchablePdfPages } from '@contracts/electronApiOcr';
import type { IOcrRecognizedPage } from '@ocr-core/recognizeOcrPages';
import { decodeOcrStructuredPageLayer } from '@contracts/ocrStructuredPageLayer';
import { sha256Hex } from '@app/platform/browser/browserStagedArtifact';
import { tesseractHocr } from '@tests/helpers/tesseractHocr';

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
                            words: [{ text: word, bbox: [10, 10, 30, 22], direction: 'ltr', spaceAfter: false }],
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
            { lines: [{ box: [1, 1, 9, 9], words: Array.from({ length: count }, () => ({ text, box: [1, 1, 9, 9] as const })) }] },
        ]),
    );
}

/** The word a chunk's serialized page layer holds. */
function layerWord(bytes: Uint8Array) {
    return decodeOcrStructuredPageLayer(bytes)!.blocks[0]!.lines[0]!.words[0]!.text;
}

describe('browser OCR capability', () => {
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

    it('refuses OCR with its reason when the browser cannot run the engine', async () => {
        vi.stubGlobal('Worker', undefined);
        try {
            const { browserOcrCapability } = await import('@app/platform/browser-api/browserOcrCapability');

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
});

describe('OCR request validation parity across desktop, browser and the assistant', () => {
    beforeEach(() => {
        vi.resetModules();
        vi.stubGlobal('Worker', function Worker() {});
        vi.stubGlobal('caches', { open: () => Promise.resolve({ match: () => Promise.resolve(undefined) }) });
    });
    afterEach(() => {
        vi.doUnmock('@app/platform/browser-api/browserOcrJob');
        vi.unstubAllGlobals();
        vi.resetModules();
    });

    async function loadEntryPoints() {
        const recognized: Array<{ selection: unknown; options: unknown }> = [];
        vi.doMock('@app/platform/browser-api/browserOcrJob', () => ({
            runBrowserOcrJob: vi.fn(async (input: { selection: unknown; options: unknown }) => {
                recognized.push({ selection: input.selection, options: input.options });
                return { kind: 'nothing-written', targeted: false, errors: [], diagnostics: [] };
            }),
        }));
        const { browserOcrCapability } = await import('@app/platform/browser-api/browserOcrCapability');
        const { validateCreateSearchablePdfPayload } = await import('@electron/features/ocr/contracts');
        const { OCR_PLATFORM_FEATURE } = await import('@contracts/ocrPlatformFeature');
        const { parseAgentOcrRunOptions } = await import('@contracts/agentOcr');
        const { validateMcpToolArguments } = await import('@electron/features/agent/mcp/mcpToolDefinitions');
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
                    const validated: unknown = validateMcpToolArguments('evb_run_action', { id: 'ocr.start', input });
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
        { languages: ['hebx'], reason: 'Unsupported OCR language: hebx' },
        { languages: ['hebx', 'eng'], reason: 'Unsupported OCR language: hebx' },
        { languages: ['eng', 'fra', 'deu', 'spa', 'ita'], reason: 'OCR recognition accepts at most 4 languages per request' },
        { languages: [' eng '], reason: 'Unsupported OCR language:  eng ' },
        { languages: ['eng', 'eng'], reason: 'Duplicate OCR language: eng' },
        { languages: [], reason: 'Choose an OCR language to recognize' },
    ])('refuses languages $languages everywhere: $reason', async ({ languages, reason }) => {
        const entry = await loadEntryPoints();
        const selection = { kind: 'all', pageCount: 2, languages };
        expect(entry.desktop(selection)).toBe(reason);
        await expect(entry.browser(selection)).resolves.toBe(reason);
        expect(entry.agent({ languages })).toBe(reason);
        expect(entry.mcp({ languages })).toBe(`evb_run_action arguments did not match its advertised schema: /languages ${reason}`);
        expect(entry.recognized).toEqual([]);
    });

    it('rounds a fractional render DPI and reads a bare page list identically on desktop and in the browser', async () => {
        const entry = await loadEntryPoints();
        const pages = [{ pageNumber: 2, languages: ['eng'] }];
        for (const options of [{ renderDpi: 299.6 }, 299.6]) {
            expect(entry.desktop({ pages }, options)).toMatchObject({ pages, options: { renderDpi: 300 } });
            await expect(entry.browser({ pages }, options)).resolves.toMatchObject({ started: true });
        }
        await vi.waitFor(() => expect(entry.recognized).toHaveLength(2));
        expect(entry.recognized).toEqual([
            { selection: pages, options: { renderDpi: 300 } },
            { selection: pages, options: { renderDpi: 300 } },
        ]);
    });

    it('refuses duplicate explicit pages and orders the rest ascending everywhere, before any job starts', async () => {
        const entry = await loadEntryPoints();
        const duplicates = [
            { pageNumber: 1, languages: ['eng'] },
            { pageNumber: 1, languages: ['eng'] },
        ];
        expect(entry.desktop(duplicates)).toBe('pages lists page 1 more than once');
        await expect(entry.browser(duplicates)).resolves.toBe('pages lists page 1 more than once');
        expect(entry.desktop({ kind: 'pages', pages: duplicates })).toBe('pages.pages lists page 1 more than once');
        await expect(entry.browser({ kind: 'pages', pages: duplicates })).resolves.toBe('pages.pages lists page 1 more than once');
        expect(entry.recognized).toEqual([]);

        const unordered = [
            { pageNumber: 3, languages: ['eng'] },
            { pageNumber: 1, languages: ['eng'] },
        ];
        const ordered = [unordered[1], unordered[0]];
        expect(entry.desktop(unordered)).toMatchObject({ pages: ordered });
        await expect(entry.browser(unordered)).resolves.toMatchObject({ started: true });
        await vi.waitFor(() => expect(entry.recognized).toHaveLength(1));
        expect(entry.recognized[0]?.selection).toEqual(ordered);
    });

    it('reads only options the request itself carries, and refuses a non-boolean acknowledgement everywhere', async () => {
        const entry = await loadEntryPoints();
        const selection = { kind: 'all', pageCount: 1, languages: ['eng'] };
        const inherited: unknown = Object.create({ supersessionPolicy: 'replace-all', replaceAllAcknowledged: true, renderDpi: 600 });
        expect(entry.desktop(selection, inherited)).toMatchObject({ options: {} });
        await expect(entry.browser(selection, inherited)).resolves.toMatchObject({ started: true });
        await vi.waitFor(() => expect(entry.recognized).toHaveLength(1));
        expect(entry.recognized[0]?.options).toEqual({});

        for (const supersessionPolicy of ['replace-evb', 'replace-all']) {
            const options = { supersessionPolicy, replaceAllAcknowledged: 'yes' };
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
            { pageNumber: 1, languages: ['eng', 'rus'] },
            { pageNumber: 2, languages: ['ell', 'heb'] },
        ];
        expect(entry.desktop(validFourAcrossPages)).toMatchObject({ pages: validFourAcrossPages });
        await expect(entry.browser(validFourAcrossPages)).resolves.toMatchObject({ started: true });

        const pages = [
            { pageNumber: 1, languages: ['eng', 'rus'] },
            { pageNumber: 2, languages: ['ell', 'heb'] },
            { pageNumber: 3, languages: ['fra'] },
        ];
        const reason = 'OCR recognition accepts at most 4 languages per request';
        expect(entry.desktop(pages)).toBe(reason);
        await expect(entry.browser(pages)).resolves.toBe(reason);
    });

    it('refuses unsupported page segmentation and unacknowledged replace-all everywhere', async () => {
        const { UNSUPPORTED_PAGE_SEGMENTATION_MODE_PROBLEM } = await import('@contracts/agentOcr');
        const { OCR_REPLACE_ALL_UNACKNOWLEDGED_PROBLEM } = await import('@contracts/electronApiOcr');
        const entry = await loadEntryPoints();
        const selection = { kind: 'all', pageCount: 1, languages: ['eng'] };
        for (const pageSegmentationMode of [0, 2, 12, 14]) {
            expect(entry.desktop(selection, { pageSegmentationMode })).toContain(UNSUPPORTED_PAGE_SEGMENTATION_MODE_PROBLEM);
            await expect(entry.browser(selection, { pageSegmentationMode })).resolves.toContain(UNSUPPORTED_PAGE_SEGMENTATION_MODE_PROBLEM);
            expect(entry.agent({ pageSegmentationMode })).toContain(UNSUPPORTED_PAGE_SEGMENTATION_MODE_PROBLEM);
            expect(entry.mcp({ pageSegmentationMode })).toContain(UNSUPPORTED_PAGE_SEGMENTATION_MODE_PROBLEM);
        }
        // The assistant's advertised schema has no null mode, and its parser agrees.
        expect(entry.agent({ pageSegmentationMode: null })).toContain(UNSUPPORTED_PAGE_SEGMENTATION_MODE_PROBLEM);
        expect(entry.mcp({ pageSegmentationMode: null })).toContain(UNSUPPORTED_PAGE_SEGMENTATION_MODE_PROBLEM);
        for (const options of [
            { supersessionPolicy: 'replace-all' },
            { supersessionPolicy: 'replace-all', replaceAllAcknowledged: false },
        ]) {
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
                { firstPage: 5, lastPage: 6 },
                { firstPage: 1, lastPage: 3 },
                { firstPage: 2, lastPage: 4 },
                { firstPage: 9, lastPage: 9 },
            ],
            languages: ['eng'],
        };
        const options = { pageSegmentationMode: 6, supersessionPolicy: 'replace-all', replaceAllAcknowledged: true };
        expect(entry.desktop(selection, options)).toMatchObject({
            pages: {
                kind: 'ranges',
                ranges: [
                    { firstPage: 1, lastPage: 6 },
                    { firstPage: 9, lastPage: 9 },
                ],
                languages: ['eng'],
            },
            options,
        });
        await expect(entry.browser(selection, options)).resolves.toMatchObject({ started: true });
        await vi.waitFor(() => expect(entry.recognized).toHaveLength(1));
        expect(entry.recognized[0]).toEqual({
            selection: {
                kind: 'ranges',
                ranges: [
                    { firstPage: 1, lastPage: 6 },
                    { firstPage: 9, lastPage: 9 },
                ],
                languages: ['eng'],
            },
            options,
        });
        expect(entry.agent({ languages: ['eng'], ...options })).toEqual({ languages: ['eng'], ...options });
        expect(entry.mcp({ languages: ['eng'], ...options })).toEqual({ languages: ['eng'], ...options });
    });
});

interface IPendingRender {
    input: IRenderBrowserScanCleanupPreviewInput;
    resolve: (rendering: IBrowserScanCleanupPreviewRendering) => void;
}

const renders = { pending: [] as IPendingRender[] };
const destroyed = { count: 0 };

/** The source boundary and the job's renders, settled by each test. */
function mockScanCleanupPreviewSource() {
    vi.doMock('@app/platform/browser-api/browserScanCleanupJob', () => ({
        resolveBrowserPreviewPageInput: vi.fn(async () => cast({})),
        renderBrowserScanCleanupWorkspacePreview: (input: IRenderBrowserScanCleanupPreviewInput) =>
            new Promise<IBrowserScanCleanupPreviewRendering>((resolve, reject) => {
                input.signal.addEventListener('abort', () => reject(new DOMException('Aborted', 'AbortError')), { once: true });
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
            readableRevision: vi.fn(async (_ref: string, expected?: { token?: string }) => ({
                blob: new Blob([new Uint8Array([1, 2, 3])]),
                token: expected?.token ?? 'revision-1',
                byteRevision: 1,
                instance: Symbol('scan-preview-source'),
            })),
        },
    }));
    vi.doMock('@app/platform/browser-api/browserPageOpsWorkerClient', () => ({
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
    vi.doMock('@app/platform/browser-api/loadBrowserPdfDocument', () => ({
        loadBrowserPdfDocument: vi.fn(async () => ({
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

const retainedBase = cast<IBrowserScanCleanupPreviewBase>({ pageSize: { pageNumber: 1 }, outputMode: 'bw' });
const halfViewport = { full: { xNormalized: 0, yNormalized: 0, widthNormalized: 0.5, heightNormalized: 0.5, rotationDegrees: 0 as const } };

function basePreviewIdOf(result: TScanCleanupPreviewWireResult) {
    return result.canceled === true ? undefined : result.basePreviewId;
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
            '@app/platform/browser-api/loadBrowserPdfDocument',
        ]) {
            vi.doUnmock(path);
        }
    });

    async function loadCapability() {
        return (await import('@app/platform/browser-api/browserScanCleanupCapability')).browserScanCleanupCapability;
    }

    it('answers a detail whose base handle is unknown, replaced or of another mode as a stale base', async () => {
        const capability = await loadCapability();
        const detailOf = (basePreviewId: string, outputMode: 'bw' | 'color' | 'mixed') =>
            capability.preview(request({ visible: false, detail: { basePreviewId, viewports: halfViewport, outputMode } }));
        const staleBase = { canceled: true, staleBase: true };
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
                    detail: { basePreviewId: firstId, viewports: halfViewport, outputMode: 'bw' },
                }),
            ),
        ).resolves.toEqual(staleBase);
        await expect(
            capability.preview(
                request({
                    ownerId: 'other-owner',
                    visible: false,
                    detail: { basePreviewId: firstId, viewports: halfViewport, outputMode: 'bw' },
                }),
            ),
        ).resolves.toEqual(staleBase);
        await expect(
            capability.preview(
                request({
                    sourcePdfPath: requireDocumentRef('/docs/other.pdf'),
                    visible: false,
                    detail: { basePreviewId: firstId, viewports: halfViewport, outputMode: 'bw' },
                }),
            ),
        ).resolves.toEqual(staleBase);
        await expect(
            capability.preview(
                request({
                    documentRevision: 'rev-other',
                    visible: false,
                    detail: { basePreviewId: firstId, viewports: halfViewport, outputMode: 'bw' },
                }),
            ),
        ).resolves.toEqual(staleBase);
        expect(renders.pending).toHaveLength(1);

        const rebuilt = capability.preview(request({ options: { ...scanCleanupPreviewOptions, thickness: 1 } }));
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
        await expect(mixed).resolves.toMatchObject({ pageNumber: 1 });
    });
});

describe('browser OCR raster size', () => {
    it('renders a UserUnit page in physical units and enforces the pixel guard on its physical size', async () => {
        const { getBrowserOcrRasterSize, renderBrowserOcrRaster } = await import('@app/platform/browser-api/browserOcrRaster');
        vi.stubGlobal('document', { createElement: () => ({ getContext: () => ({}) }) });
        onTestFinished(() => {
            vi.unstubAllGlobals();
        });
        const renderedWidths: number[] = [];
        const userUnit = 10;
        const page = cast<Parameters<typeof renderBrowserOcrRaster>[0]>({
            getViewport: ({ scale }: { scale: number }) => ({
                width: 612 * scale * userUnit,
                height: 792 * scale * userUnit,
                userUnit,
                scale,
                rotation: 0,
                transform: [scale * userUnit, 0, 0, -scale * userUnit, 0, 792 * scale * userUnit],
                clone: () => page.getViewport({ scale }),
            }),
            render: ({ viewport }: { viewport: { width: number } }) => {
                renderedWidths.push(viewport.width);
                return { promise: Promise.reject(new Error('rendered')) };
            },
        });

        // A 612x792 page with UserUnit 10 is physically 85x110 inches. At 85 DPI
        // it is 7225x9350 pixels (above the 45M pixel guard), matching desktop Poppler.
        expect(getBrowserOcrRasterSize(page, 85)).toEqual({ width: 7225, height: 9350 });
        await expect(renderBrowserOcrRaster(page, 85, new AbortController().signal)).rejects.toThrow('7225 x 9350 pixels, above the limit');
        // At 30 DPI it is physically 2550x3300 pixels and renders at physical scale.
        expect(getBrowserOcrRasterSize(page, 30)).toEqual({ width: 2550, height: 3300 });
        await expect(renderBrowserOcrRaster(page, 30, new AbortController().signal)).rejects.toThrow('rendered');
        expect(renderedWidths).toEqual([(612 * 10 * 30) / 72]);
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
        const { createBrowserOcrCheckpointStore, sweepStaleBrowserOcrCheckpoints } =
            await import('@app/platform/browser-api/browserOcrCheckpoints');
        const port = createFakeOpfsPort();
        const staleCreatedAt = Date.now() - 25 * 60 * 60 * 1000;
        await port.writeAtomic(
            'ocr-checkpoints/stale-job/meta.json',
            new TextEncoder().encode(JSON.stringify({ createdAt: staleCreatedAt })),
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
        for await (const chunk of store.iterateChunks({ maxPages: 2 })) {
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
            for await (const _chunk of store.iterateChunks({ maxPages: 5 })) {
                // Reading the chunk is what refuses it.
            }
        }).rejects.toThrow('page 4');

        await store.cleanup();
        expect([...port.files.keys()]).toEqual([]);
    });

    it('latches to memory after OPFS hits QuotaExceededError, reads mixed OPFS + memory checkpoints, and aborts chunk iteration on signal', async () => {
        const { createBrowserOcrCheckpointStore } = await import('@app/platform/browser-api/browserOcrCheckpoints');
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
        const readBack: Array<{ page: number; word: string }> = [];
        for await (const chunk of store.iterateChunks({ maxPages: 2 })) {
            chunk.pageNumbers.forEach((page, index) => {
                readBack.push({ page, word: layerWord(chunk.pageLayers[index]!) });
            });
        }
        expect(readBack).toEqual([
            { page: 1, word: 'one' },
            { page: 2, word: 'two' },
            { page: 3, word: 'three' },
        ]);

        const controller = new AbortController();
        const yielded: number[] = [];
        await expect(async () => {
            for await (const chunk of store.iterateChunks({ maxPages: 1, signal: controller.signal })) {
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
        const appendChunks: Array<{ base: number; pageNumbers: number[]; layerCount: number }> = [];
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
        vi.doMock('@app/platform/browser-api/browserOcrRaster', async (importOriginal) => {
            const actual = await importOriginal<typeof import('@app/platform/browser-api/browserOcrRaster')>();
            return {
                ...actual,
                getBrowserOcrRasterSize: () => ({ width: 100, height: 100 }),
                renderBrowserOcrRaster: vi.fn(async () => ({
                    image: new Uint8Array([80, 54, 10, 49, 32, 49, 10, 50, 53, 53, 10, 0, 0, 0]),
                })),
            };
        });
        vi.doMock('@app/platform/browser-api/browserPageOpsWorkerClient', () => ({
            runBrowserPageOpsWorkerRequest: vi.fn(async () => ({
                format: 'evb-pdf-ocr-text-visibility',
                schemaVersion: 5,
                pages: [],
            })),
        }));
        vi.doMock('@app/platform/browser-api/loadBrowserPdfDocument', () => ({
            loadBrowserPdfDocument: vi.fn(async () => ({
                getPage: vi.fn(async () => ({
                    getTextContent: async () => ({ items: [] }),
                    getViewport: () => ({ width: 612, height: 792, userUnit: 1 }),
                    getSourceDpi: vi.fn(async () => 150),
                    cleanup: () => undefined,
                })),
                loadingTask: { destroy: vi.fn(async () => undefined) },
            })),
        }));
        vi.doMock('@app/platform/browserDocumentStore', () => ({
            browserDocumentStore: {
                stores: async () => ({ durable: { port: opfs }, memory: { port: opfs } }),
                readableRevision: async () => ({ token: 'drt1:browser:doc:1', blob: new Blob([new Uint8Array(100)]) }),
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
                        instructions: { pages: Array<{ pageNumber: number; source: number }> };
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
            const { runBrowserOcrJob } = await import('@app/platform/browser-api/browserOcrJob');
            const pages = Array.from({ length: 20 }, (_, index) => ({
                pageNumber: requirePageNumber(index + 1),
                languages: ['eng'],
            }));

            const outcome = await runBrowserOcrJob({
                sourceRef: requireDocumentRef('browser://documents/a/book.pdf'),
                selection: pages,
                options: { renderDpi: 150, supersessionPolicy: 'replace-all', replaceAllAcknowledged: true },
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
                { base: 100, pageNumbers: Array.from({ length: 16 }, (_, i) => i + 1), layerCount: 16 },
                { base: 150, pageNumbers: [17, 18, 19, 20], layerCount: 4 },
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
                    options: { renderDpi: 150, supersessionPolicy: 'replace-all', replaceAllAcknowledged: true },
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
                '@app/platform/browser-api/loadBrowserPdfDocument',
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
        vi.stubGlobal('caches', { open: () => Promise.resolve({ match: () => Promise.resolve(undefined) }) });

        const { BrowserDocumentStore } = await import('@app/platform/browser/browserDocumentRepository');
        const { browserPublication } = await import('@app/platform/browser/browserPublication');
        const { createMemoryStorePort } = await import('@app/platform/browser/browserStorePort');
        const port = createMemoryStorePort();
        const store = { port, publication: browserPublication };
        const repo = new BrowserDocumentStore();
        vi.spyOn(repo, 'stores').mockResolvedValue({ durable: store, memory: store });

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
        let destroyPauseArmed = false;

        vi.doMock('@app/platform/browserDocumentStore', () => ({ browserDocumentStore: repo }));
        vi.doMock('@app/platform/browser-api/browserOcrEngineClient', () => ({
            resolveBrowserOcrLanes: () => ({ lanes: 1, preprocessLanes: 0 }),
            getBrowserOcrRecognizeLaneCount: () => 2,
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
        vi.doMock('@app/platform/browser-api/browserOcrRaster', async (importOriginal) => {
            const actual = await importOriginal<typeof import('@app/platform/browser-api/browserOcrRaster')>();
            return {
                ...actual,
                getBrowserOcrRasterSize: () => ({ width: 100, height: 100 }),
                renderBrowserOcrRaster: vi.fn(async () => ({
                    image: new Uint8Array([80, 54, 10, 49, 32, 49, 10, 50, 53, 53, 10, 0, 0, 0]),
                })),
            };
        });
        vi.doMock('@app/platform/browser-api/browserPageOpsWorkerClient', () => ({
            runBrowserPageOpsWorkerRequest: vi.fn(async () => ({
                format: 'evb-pdf-ocr-text-visibility',
                schemaVersion: 5,
                pages: [],
            })),
        }));
        vi.doMock('@app/platform/browser-api/loadBrowserPdfDocument', () => ({
            loadBrowserPdfDocument: vi.fn(async () => ({
                getPage: vi.fn(async () => ({
                    getTextContent: async () => ({ items: [] }),
                    getViewport: () => ({ width: 612, height: 792, userUnit: 1 }),
                    getSourceDpi: vi.fn(async () => 150),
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
                    async (file: { writeAt(offset: number, bytes: Uint8Array): Promise<void> }, base: number) => {
                        const tail = new TextEncoder().encode('\n%ocr-incremental-tail\n%%EOF\n');
                        await file.writeAt(base, tail);
                        // Arm the cleanup destroy pause only after stageAppend writes the tail,
                        // so earlier text-probe document handles finish unimpeded.
                        destroyPauseArmed = true;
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
            const { browserOcrCapability, commitBrowserOcrResult } = await import('@app/platform/browser-api/browserOcrCapability');
            capabilityRef = browserOcrCapability;
            const completed = Promise.withResolvers<import('@contracts/electronApiOcr').IOcrCompleteResult>();
            completed1Promise = completed.promise;
            stop = browserOcrCapability.onComplete((result) => completed.resolve(result));
            const req1 = requireRequestId('ocr-abort-cleanup-1');
            activeReq1 = req1;
            const started = await browserOcrCapability.createSearchablePdf(
                sourceRef,
                [{ pageNumber: requirePageNumber(1), languages: ['eng'] }],
                req1,
                { renderDpi: 150, supersessionPolicy: 'replace-all', replaceAllAcknowledged: true },
            );
            expect(started.started).toBe(true);

            // Wait until stageAppend has written the tail and browserOcrJob is awaiting cleanup (pdf.loadingTask.destroy).
            await enteredDestroy.promise;
            expect(await (await port.open(currentFilePath)).size()).toBeGreaterThan(await lengthBefore);

            // Cancel during cleanup await, then let cleanup finish.
            await expect(browserOcrCapability.cancel(req1)).resolves.toEqual({ canceled: true });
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
                [{ pageNumber: requirePageNumber(1), languages: ['eng'] }],
                req2,
                { renderDpi: 150, supersessionPolicy: 'replace-all', replaceAllAcknowledged: true },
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
                '@app/platform/browser-api/loadBrowserPdfDocument',
                '@app/platform/browser/browserStorePort',
            ]) {
                vi.doUnmock(path);
            }
        }
    });

    it('P0-1: refuses a second concurrent OCR request on the same document through apply and acknowledgement without disturbing the active job', async () => {
        vi.resetModules();
        vi.stubGlobal('Worker', function Worker() {});
        vi.stubGlobal('caches', { open: () => Promise.resolve({ match: () => Promise.resolve(undefined) }) });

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
            const { browserOcrCapability, commitBrowserOcrResult } = await import('@app/platform/browser-api/browserOcrCapability');
            const docRef = requireDocumentRef('browser://documents/concurrent-doc/in.pdf');
            const page = [{ pageNumber: requirePageNumber(1), languages: ['eng'] }];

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
            expect(commitAppend).toHaveBeenCalledWith(docRef, terminalA.sourceDocumentRevisionToken, 'lease-1', { ocrApplied: true });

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
            ).resolves.toEqual({ cleaned: false });

            // Once discardAppend settles, acknowledgement completes and frees the document for the next OCR job.
            releaseDiscard.resolve();
            await expect(ackPromise).resolves.toEqual({ cleaned: true });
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
            expect(commitAppend).toHaveBeenLastCalledWith(docRef, terminalE.sourceDocumentRevisionToken, 'lease-2', { ocrApplied: true });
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

    it('P0-3: surfaces OCR_DOCUMENT_TOO_LARGE and leaves document manifest untouched when memory fallback ceiling is exceeded through browserOcrCapability', async () => {
        vi.resetModules();
        vi.stubGlobal('Worker', function Worker() {});
        vi.stubGlobal('caches', { open: () => Promise.resolve({ match: () => Promise.resolve(undefined) }) });

        const stageAppend = vi.fn();
        vi.doMock('@app/platform/browserDocumentStore', () => ({
            browserDocumentStore: {
                stores: async () => ({ durable: null, memory: null }),
                readableRevision: async () => ({ token: 'drt1:browser:doc:1', blob: new Blob([new Uint8Array(100)]) }),
                stageAppend,
                discardAppend: vi.fn(async () => undefined),
            },
        }));
        vi.doMock('@app/platform/browser-api/browserOcrCheckpoints', async (importOriginal) => {
            const actual = await importOriginal<typeof import('@app/platform/browser-api/browserOcrCheckpoints')>();
            return {
                ...actual,
                createBrowserOcrCheckpointStore: (port: Parameters<typeof actual.createBrowserOcrCheckpointStore>[0], jobId?: string) =>
                    actual.createBrowserOcrCheckpointStore(port, jobId, { maxMemoryFallbackBytes: 400 }),
            };
        });
        vi.doMock('@app/platform/browser-api/browserOcrEngineClient', () => ({
            resolveBrowserOcrLanes: () => ({ lanes: 2, preprocessLanes: 0 }),
            preprocessBrowserOcrRaster: vi.fn(),
            runBrowserOcrEngine: vi.fn(async () => ({ passes: [{ stderr: '', outputs: [engineHocr('x'.repeat(500))] }] })),
        }));
        vi.doMock('@app/platform/browser-api/browserOcrModels', () => ({
            canStoreBrowserOcrModels: () => true,
            hasCachedOcrModel: vi.fn(async () => true),
            ensureBrowserOcrModel: vi.fn(async () => undefined),
            readCachedOcrModel: vi.fn(async () => new Uint8Array([1])),
        }));
        vi.doMock('@app/platform/browser-api/browserOcrRaster', async (importOriginal) => {
            const actual = await importOriginal<typeof import('@app/platform/browser-api/browserOcrRaster')>();
            return {
                ...actual,
                getBrowserOcrRasterSize: () => ({ width: 100, height: 100 }),
                renderBrowserOcrRaster: vi.fn(async () => ({
                    image: new Uint8Array([80, 54, 10, 49, 32, 49, 10, 50, 53, 53, 10, 0, 0, 0]),
                })),
            };
        });
        vi.doMock('@app/platform/browser-api/browserPageOpsWorkerClient', () => ({
            runBrowserPageOpsWorkerRequest: vi.fn(async () => ({
                format: 'evb-pdf-ocr-text-visibility',
                schemaVersion: 5,
                pages: [],
            })),
        }));
        vi.doMock('@app/platform/browser-api/loadBrowserPdfDocument', () => ({
            loadBrowserPdfDocument: vi.fn(async () => ({
                getPage: vi.fn(async () => ({
                    getTextContent: async () => ({ items: [] }),
                    getViewport: () => ({ width: 612, height: 792, userUnit: 1 }),
                    getSourceDpi: vi.fn(async () => 150),
                    cleanup: () => undefined,
                })),
                loadingTask: { destroy: vi.fn(async () => undefined) },
            })),
        }));

        try {
            const { browserOcrCapability } = await import('@app/platform/browser-api/browserOcrCapability');
            const { getBrowserOcrMemoryFallbackBytes } = await import('@app/platform/browser-api/browserOcrCheckpoints');
            const completed = Promise.withResolvers<import('@contracts/electronApiOcr').IOcrCompleteResult>();
            const stop = browserOcrCapability.onComplete((result) => completed.resolve(result));

            const started = await browserOcrCapability.createSearchablePdf(
                requireDocumentRef('browser://documents/ceiling-doc/in.pdf'),
                [
                    { pageNumber: requirePageNumber(1), languages: ['eng'] },
                    { pageNumber: requirePageNumber(2), languages: ['eng'] },
                ],
                requireRequestId('ocr-ceiling-1'),
                { renderDpi: 150, supersessionPolicy: 'replace-all', replaceAllAcknowledged: true },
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
                '@app/platform/browser-api/loadBrowserPdfDocument',
            ]) {
                vi.doUnmock(path);
            }
        }
    });
});
