import {createHash} from 'node:crypto';
import type {TObserveWasmIdentity} from '@app/platform/browser/wasmEngineIdentity';
import {browserWasmPath} from '@app/platform/browser/browserWasmAssets';
import {readFile} from 'node:fs/promises';
import {join} from 'node:path';
import {pathToFileURL} from 'node:url';
import {afterAll, beforeAll, beforeEach, describe, expect, it, onTestFinished, vi} from 'vitest';
import {
    PDFArray,
    PDFDict,
    PDFDocument,
    PDFHexString,
    PDFName,
    PDFRawStream,
    PDFRef,
    PDFStream,
    PDFString,
    decodePDFRawStream,
} from 'pdf-lib';
import type {IScanCleanupOptions} from '@contracts/scan-cleanup/domain';
import {createScanCleanupPageOverride} from '@contracts/scan-cleanup/scanCleanupPageOverrides';
import type {
    IScanCleanupWasmRenderPageRequest,
    TScanCleanupWasmReduceInkPriorRequest,
} from '@contracts/scan-cleanup/browserScanCleanupWasm';
import {decodeScanCleanupProvenanceStampHex} from '@evb/scan-cleanup/core/provenanceStamp';
import {createScanCleanupMrcPdf, SCAN_CLEANUP_MRC_FIXTURE, type IScanCleanupMrcFixturePage} from '@tests/helpers/scanCleanupMrcFixture';
import {cast} from '@tests/helpers/cast';
import {SyncReadableBlob, stubFileReaderSync} from '@tests/helpers/browserStoreFakes';
import {runScanCleanupPageOpsInMemory} from '@tests/helpers/runScanCleanupPageOpsInMemory';
import type {IBrowserScanCleanupSource} from '@app/platform/browser-api/browserScanCleanupJob';
import type {IRunScanCleanupPipelineRequest} from '@evb/scan-cleanup/core/types';

type TRecommendation = NonNullable<IRunScanCleanupPipelineRequest['outputModeRecommendations']>[string];

/*
 * Browser Scan Cleanup over compact MRC sources with every engine real and in
 * this process: page-ops (I1/I2/I3, scan raster, merge, split, overlay), the
 * single-threaded cleanup engine (render, `sample-ink`, `reduce-ink-prior`),
 * the image combiner and qpdf. Multi-page ink-calibration fixtures reuse one
 * rendered page to isolate ink calibration from repeated output rendering.
 */

type TRenderOutcome = Awaited<ReturnType<typeof import('@app/platform/browser-api/browserScanCleanupWasm').renderBrowserScanCleanupPage>>;

const mocks = vi.hoisted(() => ({
    pageOpsCalls: [] as Array<{type: string; payload: Record<string, unknown>}>,
    cleanupCalls: [] as Array<{type: string; payload: Record<string, unknown>}>,
    combineCalls: [] as Array<{fileNames: string[]; lines: string[]}>,
    cleanupRole: 'scanCleanup' as 'scanCleanup' | 'scanCleanupThreads',
    declineSelectionMask: new Set<number>(),
    excludedPaddingPages: 0,
    reuseRenderedPage: false,
    batchRenderedPage: null as Promise<TRenderOutcome> | null,
}));

const paddingRaster = Uint8Array.of(...new TextEncoder().encode('P6\n1 1\n255\n'), 255, 255, 255);

async function renderBatchFixturePage(
    request: IScanCleanupWasmRenderPageRequest,
    render: (request: IScanCleanupWasmRenderPageRequest) => Promise<TRenderOutcome>,
): Promise<TRenderOutcome> {
    const outcome = await (mocks.batchRenderedPage ??= render(request));
    if (outcome.status === 'failed') {
        return outcome;
    }
    const pageMetadata = {...outcome.result.pageMetadata, pageNumber: request.page.sourcePageIndex + 1};
    return {status: 'succeeded', result: {...outcome.result, pageMetadata, pageMetadataJson: JSON.stringify(pageMetadata)}};
}

vi.mock('@app/platform/browser-api/browserWorkerClient', async (importOriginal) => ({
    ...(await importOriginal<typeof import('@app/platform/browser-api/browserWorkerClient')>()),
    resolveBrowserPageLanes: () => ({
        producerConcurrency: 2,
        maxChunkPages: 4,
        maxInFlightPages: 4,
        maxInFlightBytes: 512 * 1024 * 1024,
    }),
}));

vi.mock('@app/platform/browser-api/browserPageOpsWorkerClient', async (importOriginal) => ({
    ...(await importOriginal<typeof import('@app/platform/browser-api/browserPageOpsWorkerClient')>()),
    runBrowserPageOpsWorkerRequest: vi.fn(
        async (type: string, payload: Record<string, unknown>, options?: {onEngineIdentity?: (sha: string) => void}) => {
            mocks.pageOpsCalls.push({type, payload});
            const engine = await import('@app/platform/browser/pdfPageEngine');
            const observe: TObserveWasmIdentity = async (digest) => {
                const sha256 = await digest;
                if (sha256 !== undefined) {
                    options?.onEngineIdentity?.(sha256);
                }
            };
            if (type === 'inspectScanCleanupPdf' && (payload.source !== undefined || payload.closeSession !== undefined)) {
                return engine.inspectScanCleanupPdfFile(cast(payload), observe);
            }
            if (type === 'extractMrcLayer') {
                const {pageNumber, role} = cast<{pageNumber: number; role: string}>(payload.request);
                if (role === 'selectionMask' && mocks.declineSelectionMask.has(pageNumber)) {
                    return {data: new Uint8Array(), report: {status: 'unsupported', reason: 'Selection mask could not be extracted'}};
                }
            }
            if (
                type === 'renderScanCleanupRaster' &&
                cast<{pageNumber: number}>(payload.request).pageNumber <= mocks.excludedPaddingPages
            ) {
                return {
                    data: paddingRaster,
                    report: {
                        status: 'rendered',
                        format: 'ppm',
                        width: 1,
                        height: 1,
                        compatibility: 'exact',
                        byteLength: paddingRaster.length,
                    },
                };
            }
            if (type === 'pageStructure') {
                return mergeInMemory(cast(payload.edit), payload.sources as Blob[], observe);
            }
            if (type === 'splitPagesFile' || type === 'overlayTextFile') {
                return runScanCleanupPageOpsInMemory(type, payload, observe);
            }
            const {tryRunBrowserPageOpsWithWasm} = await import('@app/platform/browser-api/tryRunBrowserPageOpsWithWasm');
            const answer = await tryRunBrowserPageOpsWithWasm(
                type as Parameters<typeof tryRunBrowserPageOpsWithWasm>[0],
                payload as never,
                undefined,
                observe,
            );
            // A page op 48 cannot rasterize (a JBIG2 mask that needs its globals) is painted by PDF.js, which
            // this process does not host: a blank page of the requested size stands in for its paint.
            if (type === 'renderScanCleanupRaster' && (answer as {report?: {status?: string}}).report?.status === 'unsupported') {
                const side = Math.round((POINTS * (payload.request as {dpi: number}).dpi) / 72);
                const header = new TextEncoder().encode(`P6\n${String(side)} ${String(side)}\n255\n`);
                const data = new Uint8Array(header.byteLength + side * side * 3).fill(255);
                data.set(header);
                return {
                    data,
                    report: {
                        status: 'rendered',
                        format: 'ppm',
                        width: side,
                        height: side,
                        compatibility: 'exact',
                        byteLength: data.byteLength,
                    },
                };
            }
            return answer;
        },
    ),
}));

vi.mock('@app/platform/browser-api/browserScanCleanupWorkerClient', async (importOriginal) => ({
    ...(await importOriginal<typeof import('@app/platform/browser-api/browserScanCleanupWorkerClient')>()),
    resetDrainingBrowserScanCleanupWorkers: vi.fn(),
    runBrowserScanCleanupWorkerRequest: vi.fn(
        async (type: string, payload: Record<string, unknown>, _signal: AbortSignal, onIdentity?: (sha: string, role: string) => void) => {
            mocks.cleanupCalls.push({type, payload});
            const engine = await import('@app/platform/browser-api/browserScanCleanupWasm');
            if (type === 'render-page') {
                const {page} = cast<IScanCleanupWasmRenderPageRequest>(payload);
                if (page.sourcePageIndex < mocks.excludedPaddingPages && page.options.excluded) {
                    const pageMetadata = {
                        pageNumber: page.sourcePageIndex + 1,
                        canvasScope: 'document',
                        layoutClassification: 'single-uncut-page',
                        layoutConfidence: 1,
                        cutterXPx: null,
                        rotationDegrees: 0,
                        excluded: true,
                        blankOutputsSkipped: 0,
                        outputCount: 0,
                        tier1Verdict: 'single-uncut-page',
                        reconciled: false,
                        clusterAgreement: 0,
                    };
                    return {status: 'succeeded', result: {pageMetadata, pageMetadataJson: JSON.stringify(pageMetadata), outputs: []}};
                }
            }
            const observe: TObserveWasmIdentity = async (digest) => {
                const sha256 = await digest;
                if (sha256 !== undefined) {
                    onIdentity?.(sha256, mocks.cleanupRole);
                }
            };
            if (type === 'render-page') {
                const render = (request: IScanCleanupWasmRenderPageRequest) =>
                    engine.renderBrowserScanCleanupPage(request, undefined, observe);
                return mocks.reuseRenderedPage ? renderBatchFixturePage(cast(payload), render) : render(cast(payload));
            }
            const run = {'sample-ink': engine.sampleBrowserScanCleanupInk, 'reduce-ink-prior': engine.reduceBrowserScanCleanupInkPrior}[
                type
            ];
            if (run === undefined) {
                throw new Error(`Unexpected cleanup request ${type}`);
            }
            const outcome = await run(payload as never, observe);
            return outcome;
        },
    ),
}));

vi.mock('@app/platform/browser-api/browserPdfCombineWorkerClient', () => ({
    runBrowserPdfCombineWorkerRequest: vi.fn(
        async (
            _type: string,
            payload: {inputs: Array<{fileName: string; data: Uint8Array}>; wasmImagePreprocessing: {compactManifestLines: string[]}},
            _signal: AbortSignal,
            options?: {onEngineIdentity?: (sha: string) => void},
        ) => {
            mocks.combineCalls.push({
                fileNames: payload.inputs.map((input) => input.fileName),
                lines: payload.wasmImagePreprocessing.compactManifestLines,
            });
            const combine = await import('@app/platform/browser-api/tryCombineImageInputsWithWasm');
            const outcome = await combine.tryCombineImageInputsWithWasm(
                payload.inputs,
                payload.wasmImagePreprocessing,
                undefined,
                async (digest) => {
                    const sha256 = await digest;
                    if (sha256 !== undefined) {
                        options?.onEngineIdentity?.(sha256);
                    }
                },
            );
            if (outcome.status !== 'success') {
                throw new Error(`The image combiner refused the page: ${JSON.stringify(outcome)}`);
            }
            return {data: outcome.data};
        },
    ),
}));

vi.mock('@app/platform/browser-api/browserQpdfEngineClient', async (importOriginal) => {
    const actual = await importOriginal<typeof import('@app/platform/browser-api/browserQpdfEngineClient')>();
    return {
        ...actual,
        runBrowserQpdfCommand: vi.fn(async (command: 'check', input: Uint8Array | Blob, options?: object) =>
            actual.runBrowserQpdfCommand(command, input instanceof Blob ? new Uint8Array(await input.arrayBuffer()) : input, options),
        ),
    };
});

/** A Blob read only by range, as `FileReaderSync` reads slices of a revision's File in a worker. */
class RangeBlob extends SyncReadableBlob {
    public override arrayBuffer(): Promise<ArrayBuffer> {
        return Promise.reject(new Error('A range-backed source must never be read whole'));
    }
}

const wasm = new Map<string, Uint8Array>();
const qpdfMjsUrl = pathToFileURL(join(process.cwd(), 'public/wasm/evb-qpdf.mjs')).href;

beforeAll(async () => {
    for (const name of ['evb-pdf-page-ops', 'evb-scan-cleanup', 'evb-pdf-image-combine', 'evb-qpdf']) {
        wasm.set(name, new Uint8Array(await readFile(join(process.cwd(), `public/wasm/${name}.wasm`))));
    }
    vi.stubGlobal('location', {href: 'https://viewer.test/workspace'});
    vi.stubGlobal('fetch', async (url: string | URL) => {
        const name = [...wasm.keys()].find((candidate) => new URL(String(url)).pathname.endsWith(`/${candidate}.wasm`));
        if (name === undefined) {
            throw new Error(`Unexpected fetch ${String(url)}`);
        }
        return new Response(wasm.get(name)!.slice().buffer, {headers: {'content-type': 'application/wasm'}});
    });
    stubFileReaderSync();
    await startQpdfEngine();
});

afterAll(() => {
    vi.unstubAllGlobals();
    vi.doUnmock(`https://viewer.test${browserWasmPath('evb-qpdf.mjs')}`);
});

beforeEach(() => {
    mocks.pageOpsCalls.length = 0;
    mocks.cleanupCalls.length = 0;
    mocks.combineCalls.length = 0;
    mocks.cleanupRole = 'scanCleanup';
    mocks.declineSelectionMask.clear();
    mocks.excludedPaddingPages = 0;
    mocks.reuseRenderedPage = false;
    mocks.batchRenderedPage = null;
});

/** The pinned qpdf engine's worker, in this process, behind the client's `Worker`. */
async function startQpdfEngine() {
    vi.doMock(`https://viewer.test${browserWasmPath('evb-qpdf.mjs')}`, () => import(/* @vite-ignore */ qpdfMjsUrl));
    let listener: ((event: MessageEvent<unknown>) => Promise<void>) | undefined;
    const reply: {current: ((message: unknown) => void) | null} = {current: null};
    vi.stubGlobal('self', {
        location: {href: 'https://viewer.test/workspace'},
        addEventListener: (_type: string, handler: typeof listener) => {
            listener = handler;
        },
        postMessage: (message: unknown) => reply.current?.(message),
    });
    await import('@app/platform/browser-api/browserQpdfEngine.worker');
    class InProcessQpdfWorker extends EventTarget {
        public constructor() {
            super();
            reply.current = (message) => this.dispatchEvent(new MessageEvent('message', {data: message}));
        }

        public postMessage(message: unknown) {
            queueMicrotask(() => void listener!({data: message} as MessageEvent<unknown>));
        }

        public terminate() {
            reply.current = null;
        }
    }
    vi.stubGlobal('window', {});
    vi.stubGlobal('Worker', InProcessQpdfWorker);
}

/** The page-ops merge over PDFs held in memory, as the worker runs it over files. */
async function mergeInMemory(
    edit: Parameters<typeof import('@app/platform/browser/pdfPageEngine').runPageStructureEdit>[0],
    sources: Blob[],
    observe: TObserveWasmIdentity,
) {
    const engine = await import('@app/platform/browser/pdfPageEngine');
    const documents = await Promise.all(sources.map(async (source) => new Uint8Array(await new Response(source).arrayBuffer())));
    let output = new Uint8Array(1024);
    const slice = (bytes: Uint8Array, at: number, length: number) => bytes.subarray(at, at + length);
    const sink = {
        write(bytes: Uint8Array, at: number) {
            if (at + bytes.byteLength > output.byteLength) {
                const grown = new Uint8Array(Math.max(at + bytes.byteLength, output.byteLength * 2));
                grown.set(output);
                output = grown;
            }
            output.set(bytes, at);
        },
        read: (into: Uint8Array, at: number) => into.set(slice(output, at, into.byteLength)),
    };
    const result = await engine.runPageStructureEdit(
        edit,
        {
            sources: documents.map((document) => ({
                size: document.byteLength,
                read: (into: Uint8Array, at: number) => into.set(slice(document, at, into.byteLength)),
            })),
            sink,
            async copy(copies) {
                for (const {source, from, length, at} of copies) {
                    sink.write(slice(documents[source]!, from, length), at);
                }
            },
        },
        observe,
    );
    if ('status' in result) {
        return result;
    }
    return {status: 'written', data: output.slice(0, result.length), pageCount: result.pageCount};
}

const POINTS = SCAN_CLEANUP_MRC_FIXTURE.pagePoints;

function optionsFor(outputMode: IScanCleanupOptions['outputMode']) {
    return cast<IScanCleanupOptions>({
        preserveOriginalQuality: false,
        layoutMode: 'force-single',
        outputMode,
        readingOrder: 'ltr',
        thickness: 0,
        crop: false,
        matchPageSize: false,
        pageAlignment: 'top-center',
        marginsMm: {leftMm: 0, topMm: 0, rightMm: 0, bottomMm: 0},
        despeckle: false,
        skipBlankPages: false,
        pageOverrides: {},
    });
}

/** Opens the fixture as the source owner does: its page records and raster facts from real I1 inspection. */
async function openSource(bytes: Uint8Array): Promise<IBrowserScanCleanupSource> {
    const engine = await import('@app/platform/browser/pdfPageEngine');
    const {decodePdfPageSizeRecord, toPhysicalScanCleanupRasterRow} = await import('@evb/scan-cleanup/core/policy/scanCleanupRasterPolicy');
    const {reduceScanCleanupRasterRows} = await import('@evb/scan-cleanup/core/sourceRasterFacts');
    const blob = new RangeBlob(bytes);
    let pageOpsEngineSha256: string | null = null;
    const inspected = await engine.inspectScanCleanupPdfFile({source: blob, pages: []}, async (digest) => {
        pageOpsEngineSha256 = (await digest) ?? null;
    });
    if (!('pages' in inspected)) {
        throw new Error('Fixture inspection failed');
    }
    const pageSizes = inspected.pages.map((record, index) =>
        decodePdfPageSizeRecord(record, inspected.pageCount, `page ${String(index + 1)}`),
    );
    const rows = inspected.pages.flatMap((record, index) =>
        (record.rasterUses as Parameters<typeof toPhysicalScanCleanupRasterRow>[1][]).map((use) =>
            toPhysicalScanCleanupRasterRow(index + 1, use, pageSizes[index]!.userUnit),
        ),
    );
    return {
        ref: '/fixture/mrc.pdf',
        revision: 'rev-mrc',
        pageSizes,
        pageOpsEngineSha256,
        incompleteRasterPages: new Set<number>(),
        rasterFacts: reduceScanCleanupRasterRows(rows),
        annotatedPages: new Set<number>(),
        source: blob,
        sessionId: 7,
        pdf: cast({}),
    };
}

async function runConversion(
    pages: readonly IScanCleanupMrcFixturePage[],
    outputMode: IScanCleanupOptions['outputMode'],
    recommendations?: TRecommendation,
) {
    const {bytes} = await createScanCleanupMrcPdf(pages);
    const result = await convertPdf(
        bytes,
        optionsFor(outputMode),
        recommendations === undefined ? undefined : Object.fromEntries(pages.map((_, index) => [String(index + 1), recommendations])),
    );
    return {result, bytes};
}

async function convertPdf(
    bytes: Uint8Array,
    options: IScanCleanupOptions,
    outputModeRecommendations?: IRunScanCleanupPipelineRequest['outputModeRecommendations'],
) {
    const {runBrowserScanCleanupConversion} = await import('@app/platform/browser-api/runBrowserScanCleanupConversion');
    const result = await runBrowserScanCleanupConversion({
        request: {
            sourcePdfPath: '/fixture/mrc.pdf',
            outputPdfPath: '',
            options,
            ...(outputModeRecommendations === undefined ? {} : {outputModeRecommendations}),
        },
        source: await openSource(bytes),
        readSource: async () => bytes.slice(),
        signal: new AbortController().signal,
        onProgress: () => undefined,
    });
    onTestFinished(result.release);
    return result;
}

function decodedContents(stream: PDFStream) {
    return Buffer.from(stream instanceof PDFRawStream ? decodePDFRawStream(stream).decode() : stream.getContents()).toString('latin1');
}

/** What an independent reader (pdf-lib) finds on each output page. */
async function readOutput(pdf: Blob) {
    const document = await PDFDocument.load(new Uint8Array(await pdf.arrayBuffer()));
    const stampObject = document.context.lookup(document.context.trailerInfo.Info, PDFDict).get(PDFName.of('EVBScanCleanup'));
    const stamp = stampObject instanceof PDFString || stampObject instanceof PDFHexString ? stampObject.decodeText() : null;
    return {
        stamp: stamp === null ? null : decodeScanCleanupProvenanceStampHex(stamp),
        pages: document.getPages().map((page) => {
            const contents = page.node.Contents();
            const streams =
                contents instanceof PDFStream
                    ? [contents]
                    : (contents instanceof PDFArray ? contents.asArray() : []).map(
                          (entry) => document.context.lookup(entry, PDFStream) as PDFStream,
                      );
            const images: Array<{
                filter: string | undefined;
                bytes: Uint8Array;
                smaskFilter?: string | undefined;
                smaskBytes?: Uint8Array;
            }> = [];
            const xObjects = page.node.Resources()?.lookupMaybe(PDFName.of('XObject'), PDFDict);
            for (const [, ref] of xObjects?.entries() ?? []) {
                const image = document.context.lookup(ref as PDFRef);
                if (image instanceof PDFRawStream) {
                    const smaskRef = image.dict.get(PDFName.of('SMask'));
                    const smask = smaskRef === undefined ? undefined : document.context.lookup(smaskRef);
                    images.push({
                        filter: image.dict.lookupMaybe(PDFName.of('Filter'), PDFName)?.decodeText(),
                        bytes: image.contents,
                        ...(smask instanceof PDFRawStream
                            ? {smaskFilter: smask.dict.lookupMaybe(PDFName.of('Filter'), PDFName)?.decodeText(), smaskBytes: smask.contents}
                            : {}),
                    });
                }
            }
            return {content: streams.map(decodedContents).join('\n'), images};
        }),
    };
}

const latin1 = (bytes: Uint8Array) => Buffer.from(bytes).toString('latin1');
const requestsOf = (type: string) => mocks.cleanupCalls.filter((call) => call.type === type).map((call) => call.payload);
const pageOpsOf = (type: string) => mocks.pageOpsCalls.filter((call) => call.type === type).map((call) => call.payload);

describe('browser Scan Cleanup trusted MRC (real engines)', () => {
    it("keeps an Auto mixed page's source foreground JP2 and JBIG2 selection byte for byte, placed by its affine matrix", async () => {
        const {result} = await runConversion([{mask: 'thick'}, {mask: 'thick'}], 'auto', 'mixed');
        const output = await readOutput(result.pdf);

        // I2 per page: mask, background and foreground raw streams, then the decoded background.
        const rolesByPage = new Map<number, string[]>();
        for (const payload of pageOpsOf('extractMrcLayer')) {
            const {pageNumber, role} = payload.request as {pageNumber: number; role: string};
            rolesByPage.set(pageNumber, [...(rolesByPage.get(pageNumber) ?? []), role]);
        }
        expect(Object.fromEntries(rolesByPage)).toEqual({
            1: ['selectionMask', 'background', 'foreground'],
            2: ['selectionMask', 'background', 'foreground'],
        });
        expect(pageOpsOf('extractMrcDecoded').map((payload) => payload.sessionId)).toEqual([7, 7]);
        // The engine read the JBIG2 selection and the decoded background as its trusted attachments.
        for (const render of requestsOf('render-page')) {
            expect(render.trustedMrc).toMatchObject({selectionEncoding: 'jbig2'});
            expect(latin1((render.trustedMrc as {selection: Uint8Array}).selection)).toBe(latin1(SCAN_CLEANUP_MRC_FIXTURE.thickMask));
        }
        for (const page of output.pages) {
            const foreground = page.images.find((image) => image.filter === 'JPXDecode');
            expect(foreground).toBeDefined();
            expect(latin1(foreground!.bytes)).toBe(latin1(SCAN_CLEANUP_MRC_FIXTURE.foreground));
            expect(foreground!.smaskFilter).toBe('JBIG2Decode');
            expect(latin1(foreground!.smaskBytes!)).toBe(latin1(SCAN_CLEANUP_MRC_FIXTURE.thickMask));
            // The aligned source maps its 300-px foreground onto the whole 72-pt page.
            expect(page.content).toMatch(/q 72\.00000000 0\.00000000 0\.00000000 72\.00000000 0\.00000000 0\.00000000 cm \/FgMrc\d+ Do Q/u);
        }
        expect(mocks.combineCalls.map(({fileNames}) => fileNames.filter((name) => name.includes('-source-')))).toEqual([
            ['p1-source-foreground.jp2', 'p1-source-selection.jb2e'],
            ['p2-source-foreground.jp2', 'p2-source-selection.jb2e'],
        ]);
        expect(result.summary.sourceLayersReconstructed).toBeUndefined();
        expect(Object.keys(output.stamp!.buildIds.nativeBinarySha256s).sort()).toEqual(['pdfImageCombine', 'pdfPageOps', 'scanCleanup']);
    });

    it('reconstructs a /JBIG2Globals page and an unplaced page without reading their layers, as desktop declines them', async () => {
        const {result} = await runConversion([{mask: 'thick'}, {mask: 'globals'}, {inset: true}], 'auto', 'mixed');
        const output = await readOutput(result.pdf);

        // Page 3 fails the shared geometry proof, so it is no candidate; page 2's inventory names its globals.
        expect(
            pageOpsOf('inspectScanCleanupPdf')
                .filter((payload) => Array.isArray(payload.pages) && (payload.pages as number[]).length > 0)
                .map((payload) => payload.pages),
        ).toEqual([[1, 2]]);
        expect(new Set(pageOpsOf('extractMrcLayer').map((payload) => (payload.request as {pageNumber: number}).pageNumber))).toEqual(
            new Set([1]),
        );
        const renders = (requestsOf('render-page') as Array<{page: {sourcePageIndex: number}; trustedMrc?: unknown}>).sort(
            (left, right) => left.page.sourcePageIndex - right.page.sourcePageIndex,
        );
        expect(renders.map((render) => render.trustedMrc !== undefined)).toEqual([true, false, false]);
        expect(output.pages.map((page) => page.images.some((image) => image.filter === 'JPXDecode'))).toEqual([true, false, false]);
        // The globals mask is never detached: no output page carries the source's JBIG2 globals-dependent stream.
        expect(output.pages[1]!.images.some((image) => latin1(image.bytes) === latin1(SCAN_CLEANUP_MRC_FIXTURE.maskWithGlobals))).toBe(
            false,
        );
        expect(result.summary.outputPages).toBe(3);
        expect(result.summary.sourceLayersReconstructed).toBe(true);
    });

    it('reports reconstruction when an admitted MRC page declines extraction', async () => {
        mocks.declineSelectionMask.add(2);
        const {result} = await runConversion([{mask: 'thick'}, {mask: 'thick'}], 'auto', 'mixed');

        expect(pageOpsOf('extractMrcLayer').map(({request}) => request)).toContainEqual(
            expect.objectContaining({pageNumber: 2, role: 'selectionMask'}),
        );
        const output = await readOutput(result.pdf);
        expect(output.pages.map((page) => page.images.some((image) => image.filter === 'JPXDecode'))).toEqual([true, false]);
        expect(result.summary.sourceLayersReconstructed).toBe(true);
    });

    it('calibrates the document ink prior over B&W pages that reuse their layers, as desktop does from its files', async () => {
        mocks.reuseRenderedPage = true;
        const thin = new Set([6, 12]);
        const pages = Array.from({length: 14}, (_, index): IScanCleanupMrcFixturePage =>
            thin.has(index + 1) ? {mask: 'thin', maskDecode: 'inverted'} : {mask: 'thick'},
        );
        const {result, bytes} = await runConversion(pages, 'bw');

        // Each page's layers are read once: ahead of calibration, then handed to its render.
        expect(pageOpsOf('extractMrcDecoded')).toHaveLength(14);
        expect(requestsOf('sample-ink')).toHaveLength(14);
        expect(requestsOf('reduce-ink-prior')).toHaveLength(1);
        const renders = requestsOf('render-page') as Array<{
            page: {sourcePageIndex: number; inkConsistency?: {documentInkPrior: {status: string}; sourceSample: unknown}};
        }>;
        expect(renders).toHaveLength(14);
        const browserConsistency = new Map(renders.map((render) => [render.page.sourcePageIndex + 1, render.page.inkConsistency]));
        expect([...browserConsistency.values()].every((consistency) => consistency?.documentInkPrior.status === 'calibrated')).toBe(true);

        // Desktop: its I2 batch files, sampled and reduced by the same engine through desktop's request shape.
        const desktop = await desktopInkCalibration(bytes, 14);
        for (const [pageNumber, consistency] of browserConsistency) {
            expect(consistency).toEqual(desktop.get(pageNumber));
        }
        expect(result.summary.outputPages).toBe(14);
    });

    it('drops the calibrated ink prior at the 1,024-page child boundary', async () => {
        // Twelve pages calibrate the first batch. One eligible page in the tail cannot calibrate its own prior.
        const paddingPages = 1012;
        mocks.excludedPaddingPages = paddingPages;
        mocks.reuseRenderedPage = true;
        const thick = Array.from({length: 12}, (): IScanCleanupMrcFixturePage => ({mask: 'thick'}));
        const {bytes: mrcBytes} = await createScanCleanupMrcPdf([...thick, {mask: 'thin'}]);
        const document = await PDFDocument.load(mrcBytes);
        const options = optionsFor('bw');
        for (let index = 0; index < paddingPages; index += 1) {
            document.insertPage(0, [1, 1]);
            options.pageOverrides[String(index + 1)] = createScanCleanupPageOverride({excluded: true});
        }
        const bytes = await document.save({useObjectStreams: false});
        const result = await convertPdf(bytes, options);

        const inventoryPages = pageOpsOf('inspectScanCleanupPdf')
            .map(({pages}) => pages)
            .filter((pages) => Array.isArray(pages) && pages.length > 0);
        expect(inventoryPages).toEqual([Array.from({length: 12}, (_, index) => 1013 + index), [1025]]);
        const reductions = requestsOf('reduce-ink-prior') as unknown as TScanCleanupWasmReduceInkPriorRequest[];
        expect(reductions.map(({samples}) => samples.length)).toEqual([12]);
        const renders = requestsOf('render-page') as unknown as IScanCleanupWasmRenderPageRequest[];
        const priors = new Map(renders.map(({page}) => [page.sourcePageIndex + 1, page.inkConsistency?.documentInkPrior]));
        expect(priors.get(1024)?.status).toBe('calibrated');
        expect(priors.has(1025)).toBe(true);
        expect(priors.get(1025)).toBeUndefined();
        expect([...priors.values()].filter((prior) => prior !== undefined)).toHaveLength(12);
        expect(result.summary.outputPages).toBe(13);
    });

    it('stamps the threaded cleanup build under its own role, as desktop names Host B', async () => {
        mocks.cleanupRole = 'scanCleanupThreads';
        const {result} = await runConversion([{mask: 'thick'}], 'auto', 'mixed');
        const {stamp} = await readOutput(result.pdf);
        const digest = createHash('sha256')
            .update(await readFile('public/wasm/evb-scan-cleanup.wasm'))
            .digest('hex');
        expect(stamp!.buildIds.nativeBinarySha256s).toMatchObject({scanCleanupThreads: digest});
        expect(stamp!.buildIds.nativeBinarySha256s.scanCleanup).toBeUndefined();
    });

    it('refuses to stamp a run whose pages ran on both cleanup builds', async () => {
        const client = await import('@app/platform/browser-api/browserScanCleanupWorkerClient');
        const original = vi.mocked(client.runBrowserScanCleanupWorkerRequest).getMockImplementation()!;
        let renders = 0;
        // The first page runs on Host A; a failover moves the next one to Host B.
        vi.mocked(client.runBrowserScanCleanupWorkerRequest).mockImplementation(async (type, payload, signal, onIdentity, ...rest) => {
            renders += type === 'render-page' ? 1 : 0;
            const role = renders <= 1 ? 'scanCleanup' : 'scanCleanupThreads';
            return original(type, payload, signal, (sha256) => onIdentity?.(sha256, role), ...rest);
        });
        try {
            await expectEngineChanged(runConversion([{mask: 'thick'}, {mask: 'thick'}], 'auto', 'mixed'));
        } finally {
            vi.mocked(client.runBrowserScanCleanupWorkerRequest).mockImplementation(original);
        }
    });

    it('fences a final overlay that ran on another page-ops module instead of publishing it', async () => {
        const pageOpsClient = await import('@app/platform/browser-api/browserPageOpsWorkerClient');
        const original = vi.mocked(pageOpsClient.runBrowserPageOpsWorkerRequest).getMockImplementation()!;
        vi.mocked(pageOpsClient.runBrowserPageOpsWorkerRequest).mockImplementation(async (type, payload, options) =>
            original(
                type,
                payload,
                type === 'overlayTextFile' ? {...options, onEngineIdentity: () => options?.onEngineIdentity?.('f'.repeat(64))} : options,
            ),
        );
        try {
            await expectEngineChanged(runConversion([{mask: 'thick'}], 'auto', 'mixed'));
        } finally {
            vi.mocked(pageOpsClient.runBrowserPageOpsWorkerRequest).mockImplementation(original);
        }
    });

    it('refuses to stamp a run whose cleanup engine never named its module', async () => {
        const client = await import('@app/platform/browser-api/browserScanCleanupWorkerClient');
        const original = vi.mocked(client.runBrowserScanCleanupWorkerRequest).getMockImplementation()!;
        vi.mocked(client.runBrowserScanCleanupWorkerRequest).mockImplementation(async (type, payload, signal, _onIdentity, ...rest) =>
            original(type, payload, signal, undefined, ...rest),
        );
        try {
            await expect(runConversion([{mask: 'thick'}], 'auto', 'mixed')).rejects.toThrow(
                /scanCleanup engine did not identify its module/u,
            );
        } finally {
            vi.mocked(client.runBrowserScanCleanupWorkerRequest).mockImplementation(original);
        }
    });

    it('ends the run when canceled between layer reads, writing no further plane', async () => {
        const {bytes} = await createScanCleanupMrcPdf([{mask: 'thick'}, {mask: 'thick'}]);
        const {runBrowserScanCleanupConversion} = await import('@app/platform/browser-api/runBrowserScanCleanupConversion');
        const pageOpsClient = await import('@app/platform/browser-api/browserPageOpsWorkerClient');
        const original = vi.mocked(pageOpsClient.runBrowserPageOpsWorkerRequest).getMockImplementation()!;
        const controller = new AbortController();
        vi.mocked(pageOpsClient.runBrowserPageOpsWorkerRequest).mockImplementation(async (type, payload, options) => {
            const answer = await original(type, payload, options);
            if (type === 'extractMrcLayer') {
                controller.abort(new DOMException('Canceled', 'AbortError'));
            }
            return answer;
        });
        try {
            await expect(
                runBrowserScanCleanupConversion({
                    request: {
                        sourcePdfPath: '/fixture/mrc.pdf',
                        outputPdfPath: '',
                        options: optionsFor('auto'),
                        outputModeRecommendations: {'1': 'mixed', '2': 'mixed'},
                    },
                    source: await openSource(bytes),
                    readSource: async () => bytes.slice(),
                    signal: controller.signal,
                    onProgress: () => undefined,
                }),
            ).rejects.toThrow('Canceled');
        } finally {
            vi.mocked(pageOpsClient.runBrowserPageOpsWorkerRequest).mockImplementation(original);
        }
        // Each page lane stops after the selection mask it was reading: no sibling plane is read or decoded.
        expect(
            pageOpsOf('extractMrcLayer')
                .map((payload) => (payload.request as {role: string}).role)
                .every((role) => role === 'selectionMask'),
        ).toBe(true);
        expect(pageOpsOf('extractMrcDecoded')).toHaveLength(0);
        expect(mocks.combineCalls).toEqual([]);
    });

    it('previews an eligible page through its own I3 layers and a tonal or globals page without them', async () => {
        const {bytes} = await createScanCleanupMrcPdf([{mask: 'thick'}, {mask: 'globals'}]);
        const source = await openSource(bytes);
        const {renderBrowserScanCleanupWorkspacePreview} = await import('@app/platform/browser-api/browserScanCleanupJob');
        const client = await import('@app/platform/browser-api/browserScanCleanupWorkerClient');
        const original = vi.mocked(client.runBrowserScanCleanupWorkerRequest).getMockImplementation()!;
        vi.mocked(client.runBrowserScanCleanupWorkerRequest).mockImplementation(async (type, payload, signal, onIdentity, ...rest) => {
            if (type === 'encode-png') {
                return {png: new Uint8Array([0x89, 0x50, 0x4e, 0x47])} as never;
            }
            if (type === 'render-preview') {
                mocks.cleanupCalls.push({type, payload: payload as Record<string, unknown>});
                const engine = await import('@app/platform/browser-api/browserScanCleanupWasm');
                return engine.renderBrowserScanCleanupPreview(payload as never) as never;
            }
            return original(type, payload, signal, onIdentity, ...rest);
        });
        const preview = async (pageNumber: number, outputMode: IScanCleanupOptions['outputMode']) =>
            renderBrowserScanCleanupWorkspacePreview({
                request: cast({
                    ownerId: 'owner-1',
                    sourcePdfPath: source.ref,
                    documentRevision: source.revision,
                    requestId: `req-${String(pageNumber)}-${outputMode}`,
                    pageNumber,
                    options: optionsFor(outputMode),
                    outputModeRecommendation: 'mixed',
                }),
                source: cast(source),
                signal: new AbortController().signal,
                base: null,
                emitRaw: () => undefined,
            });
        try {
            const reused = await preview(1, 'auto');
            const [render] = requestsOf('render-preview') as Array<{
                trustedMrc?: {selection: Uint8Array; selectionEncoding: string; background: Uint8Array};
            }>;
            expect(render!.trustedMrc?.selectionEncoding).toBe('raster');
            expect(decodePngSize(render!.trustedMrc!.selection)).toEqual([300, 300]);
            expect(decodePngSize(render!.trustedMrc!.background)).toEqual([150, 150]);
            expect(pageOpsOf('extractMrcDecoded').map((payload) => payload.sessionId)).toEqual([7, 7, 7]);
            expect('outputs' in reused.result && reused.result.outputs.length).toBe(1);

            mocks.cleanupCalls.length = 0;
            mocks.pageOpsCalls.length = 0;
            await preview(1, 'color');
            await preview(2, 'auto');
            // A tonal page reads no layers; the globals page stops at its selection mask.
            expect(
                pageOpsOf('extractMrcDecoded').map((payload) => (payload.request as {pageNumber: number; layer: string}).pageNumber),
            ).toEqual([2]);
            expect(requestsOf('render-preview').map((request) => request.trustedMrc !== undefined)).toEqual([false, false]);
        } finally {
            vi.mocked(client.runBrowserScanCleanupWorkerRequest).mockImplementation(original);
        }
    });
});

/** The run refused to stamp: one lane's engine change, or several lanes' together. */
async function expectEngineChanged(run: Promise<unknown>) {
    const error = await run.then(
        () => null,
        (failure: unknown) => failure,
    );
    const failures = error instanceof AggregateError ? error.errors : [error];
    expect(failures.some((failure: unknown) => failure instanceof Error && failure.name === 'BrowserScanCleanupEngineChangedError')).toBe(
        true,
    );
}

function decodePngSize(png: Uint8Array) {
    const view = new DataView(png.buffer, png.byteOffset, png.byteLength);
    return [view.getUint32(16), view.getUint32(20)];
}

/**
 * Desktop's ink calibration of the same document: its `extractPdfMrcLayersBatch` files, sampled and reduced
 * by the same engine module in desktop's `sample-ink` request shape (branch b over every eligible page).
 */
async function desktopInkCalibration(bytes: Uint8Array, pageCount: number) {
    const {mkdtemp, rm, writeFile} = await import('node:fs/promises');
    const {tmpdir} = await import('node:os');
    const {extractPdfMrcLayersBatch} = await import('@evb/scan-cleanup/adapters/extractPdfMrcLayers');
    const {runCliNativeToolCommand, runCliPageOps} = await import('@scripts/scanCleanupCliAdapters');
    const {getSharedPdfImageCombineHostWasmRunner, resolvePdfImageCombineHostWasmPath} =
        await import('@node-runtime/pdfImageCombineHostWasmRunner');
    const {resolveScanCleanupInkCalibration} = await import('@contracts/scan-cleanup/scanCleanupInkCalibration');
    const engine = await import('@app/platform/browser-api/browserScanCleanupWasm');
    const {unwrapBrowserScanCleanupOutcome} = await import('@app/platform/browser-api/browserScanCleanupJob');
    const directory = await mkdtemp(join(process.env.TMPDIR ?? tmpdir(), 'evb-desktop-ink-'));
    onTestFinished(() => rm(directory, {recursive: true, force: true}));
    const pdfPath = join(directory, 'source.pdf');
    await writeFile(pdfPath, bytes);
    const combineWasm = resolvePdfImageCombineHostWasmPath();
    const layers = await extractPdfMrcLayersBatch({
        pdfPath,
        targets: Array.from({length: pageCount}, (_, index) => ({
            pageNumber: index + 1,
            selectionMaskOutputPath: join(directory, `source-${String(index + 1)}-mrc-selection.jb2e`),
            backgroundOutputPath: join(directory, `source-${String(index + 1)}-mrc-background.ppm`),
            foregroundOutputPath: join(directory, `source-${String(index + 1)}-mrc-foreground.jp2`),
        })),
        pdfPageOpsBinary: join(process.cwd(), 'public/wasm/evb-pdf-page-ops.wasm'),
        pdfImageCombineBinary: combineWasm,
        combineImagesToPdf: async (input) => {
            (await getSharedPdfImageCombineHostWasmRunner(combineWasm)).combineImagesToFile({
                inputPaths: input.inputPaths,
                outputPath: input.outputPath,
                defaultDpi: input.dpi,
            });
        },
        runPageOps: runCliPageOps,
        runCommand: runCliNativeToolCommand,
        log: () => undefined,
        rasterConcurrency: 1,
    });
    const trustedMrcOf = (pageNumber: number) => ({
        selectionKey: layers.get(pageNumber)!.selectionMaskPath,
        backgroundKey: layers.get(pageNumber)!.backgroundPath,
        loadTrustedMrc: async () => ({
            selection: new Uint8Array(await readFile(layers.get(pageNumber)!.selectionMaskPath)),
            selectionEncoding: 'jbig2' as const,
            background: new Uint8Array(await readFile(layers.get(pageNumber)!.backgroundPath)),
        }),
    });
    const limits = {maxPixels: 160_000_000, maxDimensionPx: 40_000};
    const pageNumbers = [...layers.keys()].sort((left, right) => left - right);
    const calibration = await resolveScanCleanupInkCalibration({
        pages: pageNumbers.map((pageNumber) => ({
            sourcePageIndex: pageNumber - 1,
            outputMode: 'bw' as const,
            sourceHasBilevelLayer: true,
            thickness: 0,
            ...limits,
            trustedMrc: trustedMrcOf(pageNumber),
        })),
        inkCalibrationPages: pageNumbers.map((pageNumber) => ({sourcePageIndex: pageNumber - 1, ...limits, ...trustedMrcOf(pageNumber)})),
        engine: {
            sampleInk: async (request) => unwrapBrowserScanCleanupOutcome(await engine.sampleBrowserScanCleanupInk(request)).sample,
            reduceInkPrior: async (request) =>
                unwrapBrowserScanCleanupOutcome(await engine.reduceBrowserScanCleanupInkPrior(request)).documentInkPrior,
        },
    });
    return new Map(pageNumbers.map((pageNumber, index) => [pageNumber, calibration.pageInkConsistencies[index]]));
}
