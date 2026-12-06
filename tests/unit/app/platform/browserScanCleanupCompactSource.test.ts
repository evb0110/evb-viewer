import {browserWasmPath} from '@app/platform/browser/browserWasmAssets';
import {mkdtemp, readFile, rm, writeFile} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {join} from 'node:path';
import {pathToFileURL} from 'node:url';
import {
    decodePDFRawStream,
    drawObject,
    PDFArray,
    PDFDict,
    PDFDocument,
    PDFHexString,
    PDFName,
    PDFOperator,
    PDFOperatorNames,
    PDFRawStream,
    PDFRef,
    PDFStream,
    PDFString,
    popGraphicsState,
    pushGraphicsState,
    concatTransformationMatrix,
    StandardFonts,
} from 'pdf-lib';
import {afterAll, beforeAll, beforeEach, describe, expect, it, onTestFinished, vi} from 'vitest';
import type {TPageStructureEdit} from '@app/platform/browser/pdfPageEngine';
import {browserDocumentStore} from '@app/platform/browserDocumentStore';
import {browserPublication} from '@app/platform/browser/browserPublication';
import * as browserStorePort from '@app/platform/browser/browserStorePort';
import {createNodeStorePort} from '@document-store/nodeStorePort';
import type {IScanCleanupOptions} from '@contracts/scan-cleanup/domain';
import {decodeScanCleanupProvenanceStampHex} from '@evb/scan-cleanup/core/provenanceStamp';
import {reduceScanCleanupRasterRows} from '@evb/scan-cleanup/core/sourceRasterFacts';
import {cast} from '@tests/helpers/cast';
import {SyncReadableBlob, stubFileReaderSync} from '@tests/helpers/browserStoreFakes';
import {runScanCleanupPageOpsInMemory} from '@tests/helpers/runScanCleanupPageOpsInMemory';

/*
 * Browser Scan Cleanup Auto with compact source pages retained, as desktop's
 * `assembleWithCompactSourcePages` assembles them. The page-ops engine (split,
 * merge, overlay) and the pinned qpdf engine (interleave, check) are the real
 * WASM modules run in this process; only the cleanup engine's verdicts and the
 * drawn page PDFs are scripted.
 */

const PAGE_OPS_SHA = 'a'.repeat(64);
const SCAN_CLEANUP_SHA = 'b'.repeat(64);
const COMBINE_SHA = 'c'.repeat(64);
const PAGE_POINTS = 200;

const mocks = vi.hoisted(() => ({
    drawnPages: new Set<number>(),
    trustedMrcPages: new Set<number>(),
    combineCalls: [] as number[],
    drawnPagePadding: 0,
    pageOpsCalls: [] as string[],
    fileOutput: null as {root: string; mergePaths: string[]; mergeError?: Error} | null,
    sourceReads: [] as {operation: string; blob: Blob}[],
    staleSources: new Set<Blob>(),
}));

vi.mock('@app/platform/browser-api/browserScanCleanupWorkerClient', () => ({
    estimateBrowserScanCleanupEngineBytes: () => 1024,
    resetDrainingBrowserScanCleanupWorkers: vi.fn(),
    warmBrowserRasterIoPngWasm: vi.fn(),
    runBrowserScanCleanupWorkerRequest: vi.fn(
        async (
            _type: string,
            payload: {page: {sourcePageIndex: number}},
            _signal: AbortSignal,
            onIdentity?: (sha: string, role: 'scanCleanup' | 'scanCleanupThreads') => void,
        ) => {
            onIdentity?.(SCAN_CLEANUP_SHA, 'scanCleanup');
            return {status: 'ok', result: renderedPage(payload.page.sourcePageIndex + 1)};
        },
    ),
}));

vi.mock('@app/platform/browser-api/browserWorkerClient', async (importOriginal) => ({
    ...(await importOriginal<typeof import('@app/platform/browser-api/browserWorkerClient')>()),
    resolveBrowserPageLanes: () => ({
        producerConcurrency: 2,
        maxChunkPages: 2,
        maxInFlightPages: 4,
        maxInFlightBytes: 256 * 1024 * 1024,
    }),
}));

vi.mock('@app/platform/browser-api/browserPdfCombineWorkerClient', () => ({
    runBrowserPdfCombineWorkerRequest: vi.fn(
        async (
            _type: string,
            payload: {inputs: {fileName: string}[]},
            _signal: AbortSignal,
            options?: {onEngineIdentity?: (sha: string) => void},
        ) => {
            options?.onEngineIdentity?.(COMBINE_SHA);
            const pageNumber = Number(/^p(\d+)-/u.exec(payload.inputs[0]!.fileName)![1]);
            mocks.combineCalls.push(pageNumber);
            return {data: await createDrawnPage(pageNumber, mocks.drawnPagePadding)};
        },
    ),
}));

// The page-ops worker's requests run on the real engine in this process.
vi.mock('@app/platform/browser-api/browserPageOpsWorkerClient', async (importOriginal) => ({
    ...(await importOriginal<typeof import('@app/platform/browser-api/browserPageOpsWorkerClient')>()),
    runBrowserPageOpsWorkerRequest: vi.fn(
        async (type: string, payload: Record<string, unknown>, options?: {onEngineIdentity?: (sha: string) => void}) => {
            options?.onEngineIdentity?.(PAGE_OPS_SHA);
            mocks.pageOpsCalls.push(type);
            if (type === 'sha256SourceFile' || type === 'splitPagesFile' || type === 'overlayTextFile') {
                const blob = cast<Blob>(payload.source);
                mocks.sourceReads.push({operation: type, blob});
                if (mocks.staleSources.has(blob)) {
                    throw new DOMException('The revision file is stale', 'NotReadableError');
                }
            }
            if (type === 'renderScanCleanupRaster') {
                const header = new TextEncoder().encode('P6\n10 10\n255\n');
                const ppm = new Uint8Array(header.byteLength + 10 * 10 * 3);
                ppm.set(header);
                return {
                    data: ppm,
                    report: {status: 'rendered', format: 'ppm', width: 10, height: 10, compatibility: 'exact', byteLength: ppm.byteLength},
                };
            }
            if (type === 'pageStructure') {
                const output = payload.output;
                if (typeof output === 'string') {
                    mocks.fileOutput?.mergePaths.push(output);
                }
                const result = await mergeInMemory(payload.edit as TPageStructureEdit, payload.sources as Blob[]);
                return writeFileOutput(output, result, mocks.fileOutput?.mergeError);
            }
            if (type === 'splitPagesFile' || type === 'overlayTextFile') {
                const result = await runScanCleanupPageOpsInMemory(type, {...payload, output: null});
                return writeFileOutput(payload.output, result);
            }
            const {tryRunBrowserPageOpsWithWasm} = await import('@app/platform/browser-api/tryRunBrowserPageOpsWithWasm');
            return tryRunBrowserPageOpsWithWasm(type as Parameters<typeof tryRunBrowserPageOpsWithWasm>[0], payload as never);
        },
    ),
}));

async function writeFileOutput<T extends object>(output: unknown, result: T, failure?: Error) {
    if (typeof output !== 'string' || !('data' in result) || !(result.data instanceof Uint8Array)) {
        return result;
    }
    const {data, ...written} = result;
    await writeFile(join(mocks.fileOutput!.root, output), data);
    if (failure) {
        throw failure;
    }
    return written;
}

// The qpdf client runs the real engine worker; the check reads its Blob first,
// as the worker's `FileReaderSync` would.
vi.mock('@app/platform/browser-api/browserQpdfEngineClient', async (importOriginal) => {
    const actual = await importOriginal<typeof import('@app/platform/browser-api/browserQpdfEngineClient')>();
    return {
        ...actual,
        runBrowserQpdfCommand: vi.fn(async (command: 'check', input: Uint8Array | Blob, options?: object) =>
            actual.runBrowserQpdfCommand(command, input instanceof Blob ? new Uint8Array(await input.arrayBuffer()) : input, options),
        ),
        runBrowserQpdfCompactInterleave: vi.fn(async (primary, secondary, runs, options) => {
            const asReadable = async (input: Uint8Array | Blob) =>
                input instanceof Blob ? new SyncReadableBlob(new Uint8Array(await input.arrayBuffer())) : input;
            return actual.runBrowserQpdfCompactInterleave(await asReadable(primary), await asReadable(secondary), runs, options);
        }),
    };
});

let pageOpsWasm: Uint8Array;
let qpdfWasm: Uint8Array;
const qpdfMjsUrl = pathToFileURL(join(process.cwd(), 'public/wasm/evb-qpdf.mjs')).href;

// One engine of each kind serves the file: the qpdf client keeps its worker across tests.
beforeAll(async () => {
    pageOpsWasm = new Uint8Array(await readFile(join(process.cwd(), 'public/wasm/evb-pdf-page-ops.wasm')));
    qpdfWasm = new Uint8Array(await readFile(join(process.cwd(), 'public/wasm/evb-qpdf.wasm')));
    vi.stubGlobal('location', {href: 'https://viewer.test/workspace'});
    vi.stubGlobal('fetch', async (url: string | URL) =>
        String(url).includes('evb-qpdf')
            ? new Response(toArrayBuffer(qpdfWasm), {headers: {'content-type': 'application/wasm'}})
            : new Response(toArrayBuffer(pageOpsWasm)),
    );
    stubFileReaderSync();
    await startQpdfEngine();
});

afterAll(() => {
    vi.unstubAllGlobals();
    vi.doUnmock(`https://viewer.test${browserWasmPath('evb-qpdf.mjs')}`);
});

function toArrayBuffer(bytes: Uint8Array) {
    return bytes.slice().buffer;
}

/** The page-ops merge over PDFs held in memory, as the worker runs it over files. */
async function mergeInMemory(edit: TPageStructureEdit, sources: Blob[]) {
    const engine = await import('@app/platform/browser/pdfPageEngine');
    const documents = await Promise.all(sources.map(async (source) => new Uint8Array(await source.arrayBuffer())));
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
    const result = await engine.runPageStructureEdit(edit, {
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
    });
    if ('status' in result) {
        return result;
    }
    return {status: 'written', data: output.slice(0, result.length), pageCount: result.pageCount};
}

/** Recognizable compact image data: never decoded, so it must survive byte for byte. */
function compactImageBytes(kind: 'jpx' | 'jbig2', pageNumber: number) {
    return new TextEncoder().encode(`${kind}-page-${String(pageNumber)}-`.repeat(8));
}

/**
 * A color-layered scan, as a compact source carries it: a JPX background under
 * a JBIG2 text mask, real text, a note, and a link from each annotated page.
 */
async function createCompactSource(pageCount: number, links: Record<number, number>) {
    const document = await PDFDocument.create();
    const font = await document.embedFont(StandardFonts.Helvetica);
    const pages = Array.from({length: pageCount}, () => document.addPage([PAGE_POINTS, PAGE_POINTS]));
    for (const [index, page] of pages.entries()) {
        const pageNumber = index + 1;
        const background = document.context.register(
            document.context.stream(compactImageBytes('jpx', pageNumber), {
                Type: 'XObject',
                Subtype: 'Image',
                Width: 400,
                Height: 400,
                ColorSpace: 'DeviceRGB',
                BitsPerComponent: 8,
                Filter: 'JPXDecode',
            }),
        );
        const mask = document.context.register(
            document.context.stream(compactImageBytes('jbig2', pageNumber), {
                Type: 'XObject',
                Subtype: 'Image',
                Width: 800,
                Height: 800,
                ImageMask: true,
                BitsPerComponent: 1,
                Filter: 'JBIG2Decode',
            }),
        );
        const backgroundName = page.node.newXObject('Bg', background);
        const maskName = page.node.newXObject('Fg', mask);
        page.pushOperators(
            PDFOperator.of(PDFOperatorNames.BeginMarkedContent, [PDFName.of(`S${String(pageNumber)}`)]),
            PDFOperator.of(PDFOperatorNames.EndMarkedContent),
            pushGraphicsState(),
            concatTransformationMatrix(PAGE_POINTS, 0, 0, PAGE_POINTS, 0, 0),
            drawObject(backgroundName),
            drawObject(maskName),
            popGraphicsState(),
        );
        page.drawText(`Source page ${String(pageNumber)}`, {x: 20, y: 100, size: 12, font});
    }
    for (const [from, to] of Object.entries(links)) {
        const page = pages[Number(from) - 1]!;
        const link = document.context.register(
            document.context.obj({
                Type: 'Annot',
                Subtype: 'Link',
                Rect: [10, 10, 60, 30],
                Border: [0, 0, 0],
                Dest: [pages[to - 1]!.ref, PDFName.of('Fit')],
            }),
        );
        const note = document.context.register(
            document.context.obj({
                Type: 'Annot',
                Subtype: 'Text',
                Rect: [150, 150, 170, 170],
                Contents: PDFString.of(`Note on page ${from}`),
            }),
        );
        page.node.set(PDFName.of('Annots'), document.context.obj([link, note]));
    }
    return new Uint8Array(await document.save({useObjectStreams: false}));
}

/** I1's rows for a color-layered page: a 144-DPI tonal background under a 288-DPI bilevel layer. */
function compactRasterRows(pageCount: number) {
    return Array.from({length: pageCount}, (_, index) => [
        {pageNumber: index + 1, type: 'image', width: 400, height: 400, bitsPerComponent: 8, objectId: 100 + index, xPpi: 144, yPpi: 144},
        {pageNumber: index + 1, type: 'image', width: 800, height: 800, bitsPerComponent: 1, objectId: 200 + index, xPpi: 288, yPpi: 288},
    ]).flat();
}

/** A drawn cleanup page as the image combiner writes it: one image-free page with its marker. */
async function createDrawnPage(pageNumber: number, padding: number) {
    const document = await PDFDocument.create();
    const page = document.addPage([PAGE_POINTS, PAGE_POINTS]);
    const paint = padding > 0 ? `q ${String(PAGE_POINTS)} 0 0 ${String(PAGE_POINTS)} 0 0 cm /Noise Do Q ` : '';
    const content = document.context.register(document.context.flateStream(`${paint}/D${String(pageNumber)} BMC EMC`));
    page.node.set(PDFName.of('Contents'), content);
    if (padding > 0) {
        // Incompressible image data: the drawn page is far larger than its source.
        const noise = new Uint8Array(padding);
        let state = pageNumber;
        for (let index = 0; index < noise.length; index += 1) {
            state = (Math.imul(state, 1_103_515_245) + 12_345) >>> 0;
            noise[index] = state >>> 24;
        }
        page.node.setXObject(
            PDFName.of('Noise'),
            document.context.register(
                document.context.stream(noise, {
                    Type: 'XObject',
                    Subtype: 'Image',
                    Width: 1,
                    Height: 1,
                    ColorSpace: 'DeviceGray',
                    BitsPerComponent: 8,
                }),
            ),
        );
    }
    return new Uint8Array(await document.save({useObjectStreams: false}));
}

/** The cleanup engine's verdict on a page: unchanged unless it is drawn (here, deskewed). */
function renderedPage(pageNumber: number) {
    const drawn = mocks.drawnPages.has(pageNumber);
    const trustedMrc = mocks.trustedMrcPages.has(pageNumber);
    return {
        pageMetadata: {
            pageNumber,
            canvasScope: 'document',
            layoutClassification: 'single-uncut-page',
            layoutConfidence: 0.95,
            cutterXPx: null,
            rotationDegrees: 0,
            excluded: false,
            blankOutputsSkipped: 0,
            outputCount: 1,
            tier1Verdict: 'single-uncut-page',
            reconciled: false,
            clusterAgreement: 0,
        },
        outputs: [
            {
                metadata: {
                    half: 'full',
                    outputMode: trustedMrc ? 'mixed' : 'color',
                    ...(trustedMrc ? {trustedMrcBackgroundPreserved: true} : {}),
                    rotationDegrees: 0,
                    skewApplied: drawn,
                    skewDegrees: 0,
                    canvasWidthPx: PAGE_POINTS,
                    canvasHeightPx: PAGE_POINTS,
                    inputWidthPx: PAGE_POINTS,
                    inputHeightPx: PAGE_POINTS,
                    outputWidthPx: PAGE_POINTS,
                    outputHeightPx: PAGE_POINTS,
                    placementOffsetXPx: 0,
                    placementOffsetYPx: 0,
                    renderDpi: 72,
                    forwardTransform: {
                        matrix: [
                            [1, 0, 0],
                            [0, 1, 0],
                            [0, 0, 1],
                        ],
                    },
                    bilevelWritten: false,
                    layeredWritten: false,
                    sourcePdfPlacement: {
                        cropRect: {x: 0, y: 0, width: PAGE_POINTS, height: PAGE_POINTS},
                        contentTransform: {scale: 1, translateX: 0, translateY: 0},
                    },
                },
                planes: [{role: 'composite', encoding: 'png', width: 10, height: 10, data: new Uint8Array([pageNumber])}],
            },
        ],
    };
}

const autoOptions = cast<IScanCleanupOptions>({
    preserveOriginalQuality: false,
    layoutMode: 'auto',
    outputMode: 'auto',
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

async function runConversion(
    sourceBytes: Uint8Array,
    pageCount: number,
    options: {
        incompleteRasterPages?: number[];
        sourceBlob?: Blob;
        refreshSource?: () => Promise<Blob>;
        readSource?: () => Promise<Uint8Array>;
    } = {},
) {
    const {runBrowserScanCleanupConversion} = await import('@app/platform/browser-api/runBrowserScanCleanupConversion');
    const pageSizes = Array.from({length: pageCount}, (_, index) => ({
        pageNumber: index + 1,
        xPoints: 0,
        yPoints: 0,
        widthPoints: PAGE_POINTS,
        heightPoints: PAGE_POINTS,
        rotation: 0,
    }));
    const result = await runBrowserScanCleanupConversion({
        request: {
            sourcePdfPath: '/source/compact.pdf',
            outputPdfPath: '',
            options: autoOptions,
            // The per-page Auto decisions preview locked.
            outputModeRecommendations: Object.fromEntries(
                pageSizes.map(({pageNumber}) => [String(pageNumber), mocks.trustedMrcPages.has(pageNumber) ? 'mixed' : 'color']),
            ),
        },
        source: {
            ref: '/source/compact.pdf',
            revision: 'rev-compact',
            pageSizes,
            pageOpsEngineSha256: PAGE_OPS_SHA,
            incompleteRasterPages: new Set(options.incompleteRasterPages ?? []),
            rasterFacts: reduceScanCleanupRasterRows(compactRasterRows(pageCount)),
            annotatedPages: new Set(),
            source: options.sourceBlob ?? new SyncReadableBlob(sourceBytes),
            ...(options.refreshSource === undefined ? {} : {refreshSource: options.refreshSource}),
            pdf: cast({}),
        },
        readSource: options.readSource ?? (async () => sourceBytes.slice()),
        signal: new AbortController().signal,
        onProgress: () => undefined,
    });
    onTestFinished(result.release);
    return result;
}

function decodedContents(stream: PDFStream) {
    return Buffer.from(stream instanceof PDFRawStream ? decodePDFRawStream(stream).decode() : stream.getContents()).toString('latin1');
}

/** What a reader sees on each output page, and where its links go. */
async function readOutput(pdf: Blob) {
    const document = await PDFDocument.load(new Uint8Array(await pdf.arrayBuffer()));
    const pages = document.getPages();
    const pageNumberOf = (ref: unknown) => pages.findIndex((page) => page.ref === ref) + 1;
    const stampObject = document.context.lookup(document.context.trailerInfo.Info, PDFDict).get(PDFName.of('EVBScanCleanup'));
    const stamp = stampObject instanceof PDFString || stampObject instanceof PDFHexString ? stampObject.decodeText() : null;
    return {
        stamp: stamp === null ? null : decodeScanCleanupProvenanceStampHex(stamp),
        pages: pages.map((page) => {
            const contents = page.node.Contents();
            const streams =
                contents instanceof PDFStream
                    ? [contents]
                    : (contents?.asArray() ?? []).map((entry) => document.context.lookup(entry, PDFStream) as PDFStream);
            const markers = streams.flatMap((stream) => decodedContents(stream).match(/\/[SD]\d+ BMC/gu) ?? []);
            const images = new Map<string, string>();
            const xObjects = page.node.Resources()?.lookupMaybe(PDFName.of('XObject'), PDFDict);
            for (const [, ref] of xObjects?.entries() ?? []) {
                const image = document.context.lookup(ref);
                if (image instanceof PDFRawStream) {
                    const filter = image.dict.lookupMaybe(PDFName.of('Filter'), PDFName)?.decodeText();
                    if (filter !== undefined) {
                        images.set(filter, Buffer.from(image.contents).toString('latin1'));
                    }
                }
            }
            const annotations = (page.node.Annots()?.asArray() ?? []).map((entry) => {
                const annotation = document.context.lookup(entry, PDFDict);
                const subtype = annotation.lookup(PDFName.of('Subtype'), PDFName).decodeText();
                const dest = annotation.lookupMaybe(PDFName.of('Dest'), PDFArray);
                return dest === undefined ? subtype : `${subtype}->${String(pageNumberOf(dest.get(0) as PDFRef))}`;
            });
            return {
                singleContentStream: contents instanceof PDFStream,
                markers: markers.map((marker) => marker.replace(' BMC', '')),
                jpx: images.get('JPXDecode') ?? null,
                jbig2: images.get('JBIG2Decode') ?? null,
                annotations: annotations.sort(),
            };
        }),
    };
}

const latin1 = (bytes: Uint8Array) => Buffer.from(bytes).toString('latin1');

describe('browser Scan Cleanup Auto compact source-page retention', () => {
    beforeEach(() => {
        vi.clearAllMocks();
        mocks.drawnPages.clear();
        mocks.trustedMrcPages.clear();
        mocks.combineCalls.length = 0;
        mocks.pageOpsCalls.length = 0;
        mocks.drawnPagePadding = 0;
        mocks.fileOutput = null;
        mocks.sourceReads.length = 0;
        mocks.staleSources.clear();
    });

    it('interleaves retained and drawn pages in output order with coalesced content, single annotations and remapped links', async () => {
        // Retained 1 -> retained 4, drawn 2 -> retained 1, retained 4 -> drawn 3.
        const source = await createCompactSource(4, {1: 4, 2: 1, 4: 3});
        mocks.drawnPages.add(2).add(3);

        const result = await runConversion(source, 4);
        const output = await readOutput(result.pdf);
        const qpdf = await import('@app/platform/browser-api/browserQpdfEngineClient');

        expect(mocks.combineCalls.sort()).toEqual([2, 3]);
        expect(vi.mocked(qpdf.runBrowserQpdfCompactInterleave).mock.calls.map((call) => call[2])).toEqual([
            [
                {source: 'primary', firstPage: 1, lastPage: 1},
                {source: 'secondary', firstPage: 1, lastPage: 2},
                {source: 'primary', firstPage: 2, lastPage: 2},
            ],
        ]);
        expect(output.pages.map(({markers}) => markers)).toEqual([['/S1'], ['/D2'], ['/D3'], ['/S4']]);
        // split-pages wraps a retained page in several streams; qpdf leaves it one, and its
        // link-only overlay adds none. Drawn pages gain the source's text as an overlay stream.
        expect(output.pages.map(({singleContentStream}) => singleContentStream)).toEqual([true, false, false, true]);
        // Retained pages keep their compact image objects byte for byte; drawn pages carry none.
        expect(output.pages.map(({jpx, jbig2}) => [jpx, jbig2])).toEqual([
            [latin1(compactImageBytes('jpx', 1)), latin1(compactImageBytes('jbig2', 1))],
            [null, null],
            [null, null],
            [latin1(compactImageBytes('jpx', 4)), latin1(compactImageBytes('jbig2', 4))],
        ]);
        // Each page's link and note appear once, and every link reaches its page in the final order.
        expect(output.pages.map(({annotations}) => annotations)).toEqual([
            ['Link->4', 'Text'],
            ['Link->1', 'Text'],
            [],
            ['Link->3', 'Text'],
        ]);
        expect(output.stamp?.sourceSha256).toBe(Buffer.from(await crypto.subtle.digest('SHA-256', source.slice())).toString('hex'));
        expect(output.stamp?.buildIds.assemblerBackend).toBe('browser-wasm-pdf-page-ops');
        expect(output.stamp?.buildIds.nativeBinarySha256s).toEqual({
            scanCleanup: SCAN_CLEANUP_SHA,
            pdfImageCombine: COMBINE_SHA,
            pdfPageOps: PAGE_OPS_SHA,
        });
        expect(result.summary.outputPages).toBe(4);
    });

    it('keeps an all-retained document as its compact source pages, coalesced, without drawing any page', async () => {
        const source = await createCompactSource(3, {1: 3, 3: 2});

        const result = await runConversion(source, 3);
        const output = await readOutput(result.pdf);
        const qpdf = await import('@app/platform/browser-api/browserQpdfEngineClient');

        expect(mocks.combineCalls).toEqual([]);
        expect(mocks.pageOpsCalls).not.toContain('pageStructure');
        expect(output.pages.map(({singleContentStream, markers, jpx}) => ({singleContentStream, markers, jpx}))).toEqual(
            [1, 2, 3].map((pageNumber) => ({
                singleContentStream: true,
                markers: [`/S${String(pageNumber)}`],
                jpx: latin1(compactImageBytes('jpx', pageNumber)),
            })),
        );
        expect(output.pages.map(({annotations}) => annotations)).toEqual([['Link->3', 'Text'], [], ['Link->2', 'Text']]);
        expect(vi.mocked(qpdf.runBrowserQpdfCompactInterleave).mock.calls.map((call) => call[2])).toEqual([
            [{source: 'primary', firstPage: 1, lastPage: 3}],
        ]);
        expect(output.stamp?.buildIds.assemblerBackend).toBe('browser-wasm-pdf-page-ops');
        // No page was drawn, so no image combiner is stamped.
        expect(output.stamp?.buildIds.nativeBinarySha256s).toEqual({scanCleanup: SCAN_CLEANUP_SHA, pdfPageOps: PAGE_OPS_SHA});
    });

    it('assembles an all-drawn document as before, without splitting or interleaving', async () => {
        const source = await createCompactSource(2, {1: 2});
        mocks.drawnPages.add(1).add(2);

        const result = await runConversion(source, 2);
        const output = await readOutput(result.pdf);
        const qpdf = await import('@app/platform/browser-api/browserQpdfEngineClient');

        expect(mocks.pageOpsCalls).not.toContain('splitPagesFile');
        expect(qpdf.runBrowserQpdfCompactInterleave).not.toHaveBeenCalled();
        expect(output.pages.map(({markers, jpx, annotations}) => ({markers, jpx, annotations}))).toEqual([
            {markers: ['/D1'], jpx: null, annotations: ['Link->2', 'Text']},
            {markers: ['/D2'], jpx: null, annotations: []},
        ]);
        expect(output.stamp?.buildIds.assemblerBackend).toBe('browser-wasm-pdf-image-combine');
    });

    it.each(['release', 'merge error'] as const)(
        'merges Auto drawn pages directly to a store file and removes it on %s',
        async (outcome) => {
            const root = await mkdtemp(join(process.env.TMPDIR ?? tmpdir(), 'scan-cleanup-opfs-'));
            const port = createNodeStorePort(root);
            const durable = {port, publication: browserPublication};
            const memory = {port: browserStorePort.createMemoryStorePort(), publication: browserPublication};
            const stores = vi.spyOn(browserDocumentStore, 'stores').mockResolvedValue({durable, memory});
            // Model the OPFS path handoff with a seekable file on the local filesystem.
            const opfs = vi.spyOn(browserStorePort, 'isOpfsStorePort').mockImplementation((candidate) => candidate === port);
            onTestFinished(async () => {
                stores.mockRestore();
                opfs.mockRestore();
                await rm(root, {recursive: true, force: true});
            });
            const mergeError = new Error('Merge failed after writing its output');
            const mergePaths: string[] = [];
            mocks.fileOutput = {root, mergePaths, ...(outcome === 'merge error' ? {mergeError} : {})};
            mocks.drawnPages.add(1).add(2);
            const source = await createCompactSource(2, {});

            const conversion = runConversion(source, 2);
            if (outcome === 'release') {
                const result = await conversion;
                try {
                    expect(mergePaths).toHaveLength(1);
                    expect(result.writesFiles).toBe(true);
                    expect((await readOutput(result.pdf)).pages.map(({markers}) => markers)).toEqual([['/D1'], ['/D2']]);
                    expect((await readFile(join(root, mergePaths[0]!))).subarray(0, 5).toString()).toBe('%PDF-');
                } finally {
                    await result.release();
                }
            } else {
                await expect(conversion).rejects.toBe(mergeError);
                expect(mergePaths).toHaveLength(1);
            }
            await expect(readFile(join(root, mergePaths[0]!))).rejects.toMatchObject({code: 'ENOENT'});
            expect(await port.list('documents')).toEqual([]);
        },
    );

    it.each([true, false])('reuses the refreshed revision for split and overlay when it is readable (%s)', async (readable) => {
        const bytes = await createCompactSource(2, {});
        const stale = new SyncReadableBlob(bytes);
        const fresh = new SyncReadableBlob(bytes);
        const readSource = vi.fn(async () => bytes.slice());
        const refreshSource = vi.fn(async () => fresh);
        mocks.drawnPages.add(2);
        mocks.staleSources.add(stale);
        if (!readable) {
            mocks.staleSources.add(fresh);
        }

        const conversion = runConversion(bytes, 2, {sourceBlob: stale, refreshSource, readSource});
        const expected = [
            {operation: 'sha256SourceFile', blob: stale},
            {operation: 'sha256SourceFile', blob: fresh},
        ];
        if (readable) {
            const result = await conversion;
            expect((await readOutput(result.pdf)).pages.map(({markers}) => markers)).toEqual([['/S1'], ['/D2']]);
            expected.push({operation: 'splitPagesFile', blob: fresh}, {operation: 'overlayTextFile', blob: fresh});
        } else {
            await expect(conversion).rejects.toMatchObject({name: 'NotReadableError'});
        }
        expect(refreshSource).toHaveBeenCalledOnce();
        expect(readSource).not.toHaveBeenCalled();
        expect(mocks.sourceReads.map(({operation}) => operation)).toEqual(expected.map(({operation}) => operation));
        for (const [index, {blob}] of expected.entries()) {
            expect(mocks.sourceReads[index]!.blob).toBe(blob);
        }
    });

    it('refuses an Auto run whose compact-source inventory is incomplete instead of drawing its pages', async () => {
        const source = await createCompactSource(2, {});

        await expect(runConversion(source, 2, {incompleteRasterPages: [2]})).rejects.toThrow(
            /could not establish a bounded compact-source budget/u,
        );
        expect(mocks.combineCalls).toEqual([]);
    });

    it('refuses to publish a mixed run whose drawn pages expand past the compact-source budget', async () => {
        const source = await createCompactSource(2, {});
        mocks.drawnPages.add(2);
        mocks.drawnPagePadding = 9 * 1024 * 1024;

        await expect(runConversion(source, 2)).rejects.toThrow(/refused to publish a compact layered source/u);
    });

    it('retains a mixed page whose trusted MRC tone the cleanup preserved, interleaved with a drawn page', async () => {
        const source = await createCompactSource(2, {1: 2});
        mocks.trustedMrcPages.add(1);
        mocks.drawnPages.add(2);

        const result = await runConversion(source, 2);
        const output = await readOutput(result.pdf);

        expect(mocks.combineCalls).toEqual([2]);
        expect(output.pages.map(({markers, jpx, jbig2}) => ({markers, jpx, jbig2}))).toEqual([
            {markers: ['/S1'], jpx: latin1(compactImageBytes('jpx', 1)), jbig2: latin1(compactImageBytes('jbig2', 1))},
            {markers: ['/D2'], jpx: null, jbig2: null},
        ]);
        expect(output.pages.map(({annotations}) => annotations)).toEqual([['Link->2', 'Text'], []]);
        expect(output.stamp?.buildIds.assemblerBackend).toBe('browser-wasm-pdf-page-ops');
        expect(result.summary.outputPages).toBe(2);
    });
});
