import {mkdtemp, readFile, writeFile} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {join} from 'node:path';
import {decode as decodePng} from 'fast-png';
import {afterAll, beforeAll, beforeEach, describe, expect, it, vi} from 'vitest';
import {createScanCleanupMrcPdf, SCAN_CLEANUP_MRC_FIXTURE, type IScanCleanupMrcFixturePage} from '@tests/helpers/scanCleanupMrcFixture';
import {removeTemporaryDirectory} from '@tests/helpers/removeTemporaryDirectory';
import {cast} from '@tests/helpers/cast';
import type {IBrowserScanCleanupSource} from '@app/platform/browser-api/browserScanCleanupJob';
import type {IPdfPageSize} from '@evb/scan-cleanup/core/types';
import {pageOpsPort} from '@tests/helpers/scanCleanupTestPorts';

/*
 * The compact MRC layers browser Scan Cleanup reuses, read by the real
 * `evb-pdf-page-ops.wasm` in this process over range-only Blobs: I1 inventory
 * (op 46), I2 raw streams (op 47) and I3 decoded layers (op 49). Desktop's own
 * batch adapter runs beside it over the same file, through its page-ops runner
 * and host image combiner, so the browser's layers are compared byte for byte
 * with the files desktop hands its engine.
 */

const PAGE_OPS_SHA = 'a'.repeat(64);

const mocks = vi.hoisted(() => ({
    calls: [] as Array<{type: string; payload: Record<string, unknown>}>,
    beforeCall: null as ((type: string, payload: Record<string, unknown>) => void) | null,
}));

// The page-ops worker's requests run on the real engine in this process, as `browserPageOps.worker` runs them.
vi.mock('@app/platform/browser-api/browserPageOpsWorkerClient', async (importOriginal) => ({
    ...(await importOriginal<typeof import('@app/platform/browser-api/browserPageOpsWorkerClient')>()),
    runBrowserPageOpsWorkerRequest: vi.fn(
        async (type: string, payload: Record<string, unknown>, options?: {onEngineIdentity?: (sha: string) => void}) => {
            mocks.calls.push({type, payload});
            mocks.beforeCall?.(type, payload);
            options?.onEngineIdentity?.(PAGE_OPS_SHA);
            if (type === 'inspectScanCleanupPdf' && payload.source !== undefined) {
                const engine = await import('@app/platform/browser/pdfPageEngine');
                return engine.inspectScanCleanupPdfFile(cast(payload));
            }
            const {tryRunBrowserPageOpsWithWasm} = await import('@app/platform/browser-api/tryRunBrowserPageOpsWithWasm');
            return tryRunBrowserPageOpsWithWasm(type as Parameters<typeof tryRunBrowserPageOpsWithWasm>[0], payload as never);
        },
    ),
}));

/** A Blob read only by range, as `FileReaderSync` reads slices of a revision's File in a worker. */
class RangeBlob extends Blob {
    public readonly wholeReads = {count: 0};

    public constructor(private readonly contents: Uint8Array) {
        super([]);
    }

    public override get size() {
        return this.contents.byteLength;
    }

    public override slice(start = 0, end = this.contents.byteLength): Blob {
        return new RangeBlob(this.contents.slice(start, end));
    }

    public read() {
        return this.contents.slice().buffer;
    }

    public override arrayBuffer(): Promise<ArrayBuffer> {
        this.wholeReads.count += 1;
        return Promise.reject(new Error('A range-backed MRC read must never read its document whole'));
    }
}

let pageOpsWasm: Uint8Array;
let scratch: string;

beforeAll(async () => {
    pageOpsWasm = new Uint8Array(await readFile(join(process.cwd(), 'public/wasm/evb-pdf-page-ops.wasm')));
    scratch = await mkdtemp(join(process.env.TMPDIR ?? tmpdir(), 'evb-mrc-layers-'));
});

afterAll(async () => {
    await removeTemporaryDirectory(scratch);
});

beforeEach(() => {
    mocks.calls.length = 0;
    mocks.beforeCall = null;
    vi.stubGlobal('location', {href: 'https://viewer.test/workspace'});
    vi.stubGlobal('fetch', async () => new Response(pageOpsWasm.slice().buffer));
    vi.stubGlobal(
        'FileReaderSync',
        class {
            public readAsArrayBuffer(blob: Blob) {
                if (!(blob instanceof RangeBlob)) {
                    throw new TypeError('Expected a RangeBlob slice');
                }
                return blob.read();
            }
        },
    );
});

const POINTS = SCAN_CLEANUP_MRC_FIXTURE.pagePoints;
const FOREGROUND_PX = SCAN_CLEANUP_MRC_FIXTURE.foregroundPx;
const BACKGROUND_PX = SCAN_CLEANUP_MRC_FIXTURE.backgroundPx;

/** The page view I1 records for an aligned fixture page, as the source owner decodes it. */
function alignedPageSize(pageNumber: number): IPdfPageSize {
    return {
        pageNumber,
        xPoints: 0,
        yPoints: 0,
        widthPoints: POINTS,
        heightPoints: POINTS,
        rotation: 0,
        allImagesPageAligned: true,
        mediaXPoints: 0,
        mediaYPoints: 0,
        mediaWidthPoints: POINTS,
        mediaHeightPoints: POINTS,
        dominantImageWidthPoints: POINTS,
        dominantImageHeightPoints: POINTS,
        dominantImageWidthPx: FOREGROUND_PX,
        dominantImageHeightPx: FOREGROUND_PX,
    };
}

async function openFixture(pages: readonly IScanCleanupMrcFixturePage[], sessionId?: number) {
    const {bytes, objects} = await createScanCleanupMrcPdf(pages);
    const blob = new RangeBlob(bytes);
    const source = cast<IBrowserScanCleanupSource>({
        ref: '/fixture/mrc.pdf',
        revision: 'rev-mrc',
        source: blob,
        ...(sessionId === undefined ? {} : {sessionId}),
    });
    return {bytes, blob, objects, source};
}

const ppmHeader = (width: number, height: number) => new TextEncoder().encode(`P6\n${String(width)} ${String(height)}\n255\n`);

describe('browser compact MRC layer reads (real page-ops WASM)', () => {
    it('copies each I2 raw stream byte for byte and declines a /JBIG2Globals mask before writing any byte', async () => {
        const {blob} = await openFixture([{mask: 'thick'}, {mask: 'globals'}]);
        const {planBrowserMrcLayerExtraction} = await import('@app/platform/browser-api/browserScanCleanupMrcLayers');
        const {tryRunBrowserPageOpsWithWasm} = await import('@app/platform/browser-api/tryRunBrowserPageOpsWithWasm');
        const plans = await planBrowserMrcLayerExtraction(cast({source: blob}), [1, 2], {signal: new AbortController().signal});

        // I1 already marks page 2's globals, so I2 never plans it; op 47 still refuses it when asked directly.
        expect([...plans.keys()]).toEqual([1]);
        const [mask, background, foreground] = plans.get(1)!.requests;
        expect([mask.role, background.role, foreground.role]).toEqual(['selectionMask', 'background', 'foreground']);
        for (const [request, expected] of [
            [mask, SCAN_CLEANUP_MRC_FIXTURE.thickMask],
            [background, SCAN_CLEANUP_MRC_FIXTURE.background],
            [foreground, SCAN_CLEANUP_MRC_FIXTURE.foreground],
        ] as const) {
            const result = await tryRunBrowserPageOpsWithWasm('extractMrcLayer', {source: blob, request});
            expect(result).toMatchObject({report: {status: 'extracted', byteLength: expected.byteLength}});
            expect('data' in result && Buffer.from(result.data).equals(Buffer.from(expected))).toBe(true);
        }

        const {inspectScanCleanupPdfFile} = await import('@app/platform/browser/pdfPageEngine');
        const inventory = await inspectScanCleanupPdfFile({source: blob, pages: [2]});
        const globalsMask =
            'pages' in inventory
                ? (inventory.pages[0]!.rasterUses as Array<Record<string, unknown>>).find((use) => use.kind === 'smask')!
                : null;
        expect(globalsMask).toMatchObject({hasJbig2Globals: true});
        const refused = await tryRunBrowserPageOpsWithWasm('extractMrcLayer', {
            source: blob,
            request: {
                ...mask,
                pageNumber: 2,
                objectNumber: globalsMask!.actualObjectNumber as number,
                parentObjectNumber: globalsMask!.objectNumber as number,
                expectedStreamLength: globalsMask!.streamLength as number,
            },
        });
        expect(refused).toEqual({data: new Uint8Array(0), report: {status: 'unsupported', reason: 'jbig2-globals'}});
        expect(blob.wholeReads.count).toBe(0);
    });

    it('fails a descriptor whose stream length or polarity the source contradicts, writing nothing', async () => {
        const {blob, source} = await openFixture([{mask: 'thick'}]);
        const {planBrowserMrcLayerExtraction} = await import('@app/platform/browser-api/browserScanCleanupMrcLayers');
        const {tryRunBrowserPageOpsWithWasm} = await import('@app/platform/browser-api/tryRunBrowserPageOpsWithWasm');
        const [mask] = (await planBrowserMrcLayerExtraction(source, [1], {signal: new AbortController().signal})).get(1)!.requests;

        for (const request of [
            {...mask, expectedStreamLength: mask.expectedStreamLength + 1},
            {...mask, expectedDecodePolarity: 'inverted' as const},
        ]) {
            const result = await tryRunBrowserPageOpsWithWasm('extractMrcLayer', {source: blob, request});
            expect(result).toMatchObject({status: 'failed', error: {code: 'invalid-request'}});
        }
    });

    it('refuses a range-backed layer read where no FileReaderSync can read the Blob', async () => {
        const {blob} = await openFixture([{mask: 'thick'}]);
        vi.stubGlobal('FileReaderSync', undefined);
        const {tryRunBrowserPageOpsWithWasm} = await import('@app/platform/browser-api/tryRunBrowserPageOpsWithWasm');

        const result = await tryRunBrowserPageOpsWithWasm('extractMrcDecoded', {
            source: blob,
            request: {pageNumber: 1, layer: 'background', backgroundFormat: 'ppm', maxPixels: 1_000_000},
        });
        expect(result).toMatchObject({status: 'failed', error: {code: 'invalid-request'}});
        expect(blob.wholeReads.count).toBe(0);
    });

    it('extracts the I3 preview tuple under the revision session and declines a /JBIG2Globals or unplaced page', async () => {
        const {source, blob} = await openFixture(
            [{mask: 'thick'}, {mask: 'thin', maskDecode: 'inverted'}, {mask: 'globals'}, {inset: true}],
            41,
        );
        const {extractBrowserPreviewMrcLayers} = await import('@app/platform/browser-api/browserScanCleanupMrcLayers');
        const signal = new AbortController().signal;

        const thick = await extractBrowserPreviewMrcLayers(source, alignedPageSize(1), signal);
        const inverted = await extractBrowserPreviewMrcLayers(source, alignedPageSize(2), signal);
        expect(thick).toMatchObject({
            backgroundDpi: 150,
            foregroundDpi: 300,
            foregroundWidth: FOREGROUND_PX,
            foregroundHeight: FOREGROUND_PX,
        });
        expect(Buffer.from(thick!.foreground).equals(Buffer.from(SCAN_CLEANUP_MRC_FIXTURE.foreground))).toBe(true);
        // I3 normalizes the selection: ink is 255 whatever the source polarity, so the two pages' masks invert each other's sense.
        const thickMask = decodePng(thick!.trustedMrc.selection);
        const invertedMask = decodePng(inverted!.trustedMrc.selection);
        expect([thickMask.width, thickMask.height, thickMask.channels, thickMask.depth]).toEqual([FOREGROUND_PX, FOREGROUND_PX, 1, 8]);
        expect(thick!.trustedMrc.selectionEncoding).toBe('raster');
        expect(thick!.selectionMaskDecode).toBe('default');
        expect(decodePng(thick!.trustedMrc.background)).toMatchObject({width: BACKGROUND_PX, height: BACKGROUND_PX});
        // Glyph block at (8..16, 8..14) on the thick page; the inverted page draws its strokes elsewhere.
        expect(thickMask.data[10 * FOREGROUND_PX + 10]).not.toBe(thickMask.data[2 * FOREGROUND_PX + 2]);
        expect(invertedMask.data.length).toBe(FOREGROUND_PX * FOREGROUND_PX);

        // Every layer read named the revision's session.
        const decodedCalls = mocks.calls.filter((call) => call.type === 'extractMrcDecoded');
        expect(decodedCalls.map((call) => call.payload.sessionId)).toEqual(Array(6).fill(41));
        expect(decodedCalls.slice(0, 3).map((call) => (call.payload.request as {layer: string}).layer)).toEqual([
            'selectionMask',
            'foreground',
            'background',
        ]);

        mocks.calls.length = 0;
        expect(await extractBrowserPreviewMrcLayers(source, alignedPageSize(3), signal)).toBeNull();
        // The selection mask is read first, so the globals page stops there.
        expect(mocks.calls.map((call) => (call.payload.request as {layer: string}).layer)).toEqual(['selectionMask']);
        // An inset page's layers do not cover its displayed page.
        expect(await extractBrowserPreviewMrcLayers(source, {...alignedPageSize(4)}, signal)).toBeNull();
        expect(blob.wholeReads.count).toBe(0);
    });

    it('stops between plane writes when the preview is superseded', async () => {
        const {source} = await openFixture([{mask: 'thick'}], 42);
        const {extractBrowserPreviewMrcLayers} = await import('@app/platform/browser-api/browserScanCleanupMrcLayers');
        const controller = new AbortController();
        mocks.beforeCall = (type, payload) => {
            if (type === 'extractMrcDecoded' && (payload.request as {layer: string}).layer === 'foreground') {
                controller.abort(new DOMException('Superseded', 'AbortError'));
            }
        };

        await expect(extractBrowserPreviewMrcLayers(source, alignedPageSize(1), controller.signal)).rejects.toThrow('Superseded');
        // The foreground read in flight finishes; the background is never written.
        expect(mocks.calls.map((call) => (call.payload.request as {layer: string}).layer)).toEqual(['selectionMask', 'foreground']);
    });

    it("reads batch layers byte for byte as desktop's I2 batch writes them, declining the same pages", async () => {
        const pages: IScanCleanupMrcFixturePage[] = [
            {mask: 'thick'},
            {mask: 'thin', maskDecode: 'inverted'},
            {mask: 'globals'},
            {inset: true},
        ];
        const {bytes, source} = await openFixture(pages, 43);
        const {extractBrowserBatchMrcLayers, planBrowserMrcLayerExtraction} =
            await import('@app/platform/browser-api/browserScanCleanupMrcLayers');
        const signal = new AbortController().signal;
        const plans = await planBrowserMrcLayerExtraction(source, [1, 2, 3, 4], {signal});
        const browser = new Map<number, Awaited<ReturnType<typeof extractBrowserBatchMrcLayers>>>();
        for (const plan of plans.values()) {
            browser.set(plan.pageNumber, await extractBrowserBatchMrcLayers(source, plan, {signal}));
        }

        const desktop = await runDesktopMrcBatch(bytes, [1, 2, 3, 4]);

        // Page 3 (globals) is never planned; page 4's I2 copies succeed as on desktop, and the
        // conversion's geometry rule (not the reader) declines it, as desktop's caller does.
        expect([...plans.keys()].sort()).toEqual([...desktop.layers.keys()].sort());
        expect([...desktop.layers.keys()].sort()).toEqual([1, 2, 4]);
        for (const [pageNumber, files] of desktop.layers) {
            const layers = browser.get(pageNumber)!;
            expect(layers).not.toBeNull();
            expect(Buffer.from(layers!.trustedMrc.selection).equals(await readFile(files.selectionMaskPath))).toBe(true);
            expect(Buffer.from(layers!.foreground).equals(await readFile(files.foregroundPath))).toBe(true);
            // The browser decodes the background in place of desktop's 72-DPI wrap and op 48 render: same P6 bytes.
            expect(Buffer.from(layers!.trustedMrc.background).equals(await readFile(files.backgroundPath))).toBe(true);
            expect(layers).toMatchObject({
                backgroundDpi: files.backgroundDpi,
                foregroundDpi: files.foregroundDpi,
                foregroundWidth: files.foregroundWidth,
                foregroundHeight: files.foregroundHeight,
                selectionMaskDecode: files.selectionMaskDecode,
            });
        }
        expect(browser.get(2)!.selectionMaskDecode).toBe('inverted');
        // The same I2 descriptors, in the same order, reached the engine on both hosts.
        expect([...plans.values()].flatMap((plan) => plan.requests)).toEqual(desktop.descriptors);
        expect(
            Buffer.from(browser.get(1)!.trustedMrc.background.subarray(0, 15)).equals(Buffer.from(ppmHeader(BACKGROUND_PX, BACKGROUND_PX))),
        ).toBe(true);
    });
});

interface IDesktopMrcBatch {
    layers: Map<
        number,
        {
            backgroundPath: string;
            foregroundPath: string;
            selectionMaskPath: string;
            backgroundDpi: number;
            foregroundDpi: number;
            foregroundWidth: number;
            foregroundHeight: number;
            selectionMaskDecode: 'default' | 'inverted';
        }
    >;
    descriptors: unknown[];
}

/** Desktop's `extractPdfMrcLayersBatch` over the same PDF: its page-ops runner and host image combiner, in this process. */
async function runDesktopMrcBatch(bytes: Uint8Array, pageNumbers: readonly number[]): Promise<IDesktopMrcBatch> {
    const {extractPdfMrcLayersBatch} = await import('@evb/scan-cleanup/adapters/extractPdfMrcLayers');
    const {runCliNativeToolCommand, runCliPageOps} = await import('@scripts/scanCleanupCliAdapters');
    const {getSharedPdfImageCombineHostWasmRunner, resolvePdfImageCombineHostWasmPath} =
        await import('@node-runtime/pdfImageCombineHostWasmRunner');
    const directory = await mkdtemp(join(scratch, 'desktop-'));
    const pdfPath = join(directory, 'source.pdf');
    await writeFile(pdfPath, bytes);
    const combineWasm = resolvePdfImageCombineHostWasmPath();
    const descriptors: unknown[] = [];
    const layers = await extractPdfMrcLayersBatch({
        pdfPath,
        targets: pageNumbers.map((pageNumber) => ({
            pageNumber,
            selectionMaskOutputPath: join(directory, `source-${String(pageNumber)}-mrc-selection.jb2e`),
            backgroundOutputPath: join(directory, `source-${String(pageNumber)}-mrc-background.ppm`),
            foregroundOutputPath: join(directory, `source-${String(pageNumber)}-mrc-foreground.jp2`),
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
        runPageOps: pageOpsPort((wasmPath, request, options) => {
            if (request.kind === 'extractMrcLayer') {
                descriptors.push(request.instructions);
            }
            return runCliPageOps(wasmPath, request, options);
        }),
        runCommand: runCliNativeToolCommand,
        log: () => undefined,
        rasterConcurrency: 1,
    });
    return {layers: layers as IDesktopMrcBatch['layers'], descriptors};
}
