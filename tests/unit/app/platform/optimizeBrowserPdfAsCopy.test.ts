import {readFile} from 'node:fs/promises';
import {join} from 'node:path';
import {PDFDocument, StandardFonts} from 'pdf-lib';
import {beforeEach, describe, expect, it, vi} from 'vitest';
import type {IPdfOptimizeProgress} from '@contracts/electronApiDocuments';
import {requireDocumentRef} from '@contracts/documentRef';
import {createRequestId} from '@contracts/shared';
import {tryRunBrowserPageOpsWithWasm, isBrowserPageOpsWasmFailure} from '@app/platform/browser-api/tryRunBrowserPageOpsWithWasm';
import type {IRecompressImagesInstructions, IReplacePageImagesInstructions} from '@contracts/browserPageOpsWriters';

const NativeWebAssembly = WebAssembly;

const state = vi.hoisted(() => ({
    sourceBytes: new Uint8Array(),
    publishedBytes: null as Uint8Array | null,
    progressEvents: [] as IPdfOptimizeProgress[],
    renderedPageNumbers: [] as number[],
    pdfjsOpenedCount: 0,
    combineCalls: 0,
    compactReplacementPdf: new Uint8Array(),
    classifyCalls: 0,
    recompressInstructions: [] as IRecompressImagesInstructions[],
    finishCalls: [] as Array<{compressStreams: boolean; linearize: boolean; requireRewrite?: boolean}>,
}));

vi.mock('@app/platform/browserDocumentStore', () => ({
    browserDocumentStore: {
        readableRevision: async () => ({blob: new Blob([state.sourceBytes as Uint8Array<ArrayBuffer>]), token: 'rev-1'}),
        assertDocumentRevisionCurrent: async () => undefined,
        getSourceRef: async () => requireDocumentRef('/browser/source.pdf'),
        createStoredDocument: async (_name: string, bytes: Uint8Array) => {
            state.publishedBytes = bytes;
            return requireDocumentRef('/browser/staged.pdf');
        },
        remove: async () => undefined,
    },
}));

vi.mock('@app/platform/browser/browserStagedArtifact', () => ({
    createBrowserStoreStagedArtifact: async () => ({kind: 'staged'}),
    sha256Hex: async () => '0'.repeat(64),
}));

const unsignedConformance = vi.hoisted(() => ({
    isSigned: false,
    isEncrypted: false,
    isTagged: false,
    hasAcroForm: false,
    hasXfa: false,
    pdfaLevel: null,
    pdfaMetadataReason: 'absent',
}));

vi.mock('@app/platform/browser-api/browserPdfValidation', () => ({
    analyzeBrowserPdfConformance: async () => unsignedConformance,
    analyzeBrowserPdfConformanceData: async () => unsignedConformance,
    validateBrowserPdfData: async () => ({
        isValid: true,
        exitCode: 0,
        warnings: [],
        errors: [],
    }),
}));

vi.mock('@app/platform/browser-api/browserSaveTargets', () => ({
    finishBrowserPdfOptimizeCandidate: async (
        _bytes: Uint8Array,
        options: {compressStreams: boolean; linearize: boolean; requireRewrite?: boolean},
    ) => {
        state.finishCalls.push({
            compressStreams: options.compressStreams,
            linearize: options.linearize,
            ...(options.requireRewrite === undefined ? {} : {requireRewrite: options.requireRewrite}),
        });
        return null;
    },
    savePdfAsFromWorkingCopy: async () => requireDocumentRef('/browser/saved.pdf'),
}));

vi.mock('@app/platform/browser-api/documentsMenuCapability', () => ({
    emitBrowserPdfOptimizeProgress: (progress: IPdfOptimizeProgress) => {
        state.progressEvents.push(progress);
    },
}));

vi.mock('@app/platform/browser-api/browserPdfjsDocumentInit', () => ({
    createPdfjsDocumentInit: (_lib: unknown, data: Uint8Array) => ({data}),
    createPdfjsDocumentInitFromBrowserDocument: async () => ({data: state.sourceBytes}),
    getPdfjsLib: async () => ({
        getDocument: () => {
            state.pdfjsOpenedCount += 1;
            const destroy = async () => undefined;
            return {
                promise: (async () => {
                    const loaded = await PDFDocument.load(state.sourceBytes);
                    return {
                        numPages: loaded.getPageCount(),
                        loadingTask: {destroy},
                        getPage: async (pageNumber: number) => ({
                            pageNumber,
                            getViewport: () => ({
                                width: 100,
                                height: 100,
                            }),
                            cleanup: () => undefined,
                        }),
                    };
                })(),
                destroy,
            };
        },
    }),
}));

vi.mock('@app/platform/browser-api/browserPdfRaster', () => ({
    renderBrowserPdfRaster: async (page: {pageNumber: number}) => {
        state.renderedPageNumbers.push(page.pageNumber);
        const header = new TextEncoder().encode('P6\n1 1\n255\n');
        const image = new Uint8Array(header.byteLength + 3);
        image.set(header);
        image.set([255, 255, 255], header.byteLength);
        return {image};
    },
}));

vi.mock('@app/platform/browser-api/browserPdfCombineWorkerClient', () => ({
    runBrowserPdfCombineWorkerRequest: async () => {
        state.combineCalls += 1;
        return {data: state.compactReplacementPdf};
    },
}));

async function runWasmRead<K extends 'readPageSizes' | 'inspectPdfOptimize'>(type: K, source: Blob) {
    const result = await tryRunBrowserPageOpsWithWasm(type, {source});
    if (isBrowserPageOpsWasmFailure(result)) {
        throw new Error(result.error.message);
    }
    return result;
}

vi.mock('@app/platform/browser-api/browserPageOpsCore', () => ({
    readPdfPageCount: async (source: Blob) => (await runWasmRead('readPageSizes', source)).pageCount,
    inspectPdfOptimize: (source: Blob) => runWasmRead('inspectPdfOptimize', source),
    classifyPdfPageImages: async (source: Uint8Array | Blob, pages: number[] = []) => {
        state.classifyCalls += 1;
        const blob = source instanceof Blob ? source : new Blob([source as Uint8Array<ArrayBuffer>]);
        const result = await tryRunBrowserPageOpsWithWasm('classifyPageImages', {
            source: blob,
            pages,
        });
        if (isBrowserPageOpsWasmFailure(result)) {
            throw new Error(result.error.message);
        }
        return result;
    },
    replacePdfPageImages: async (data: Uint8Array, replacementPdfs: Uint8Array[], instructions: IReplacePageImagesInstructions) => {
        const result = await tryRunBrowserPageOpsWithWasm('replacePageImages', {
            data,
            replacementPdfs,
            instructions,
        });
        if (isBrowserPageOpsWasmFailure(result)) {
            throw new Error(result.error.message);
        }
        return result;
    },
    recompressPdfImages: async (data: Uint8Array, instructions: IRecompressImagesInstructions) => {
        state.recompressInstructions.push(instructions);
        const result = await tryRunBrowserPageOpsWithWasm('recompressImages', {
            data,
            instructions,
        });
        if (isBrowserPageOpsWasmFailure(result)) {
            throw new Error(result.error.message);
        }
        return result;
    },
}));

function toArrayBuffer(data: Uint8Array): ArrayBuffer {
    const copy = new ArrayBuffer(data.byteLength);
    new Uint8Array(copy).set(data);
    return copy;
}

describe('optimizeBrowserPdfAsCopy preflight', () => {
    beforeEach(async () => {
        vi.clearAllMocks();
        state.publishedBytes = null;
        state.progressEvents = [];
        state.renderedPageNumbers = [];
        state.pdfjsOpenedCount = 0;
        state.combineCalls = 0;
        state.classifyCalls = 0;
        state.recompressInstructions = [];
        state.finishCalls = [];
        vi.stubGlobal('location', {href: 'https://viewer.test/workspace'});
        vi.stubGlobal('WebAssembly', NativeWebAssembly);
        const wasmBytes = await readFile(join(process.cwd(), 'public/wasm/evb-pdf-page-ops.wasm'));
        vi.stubGlobal(
            'fetch',
            vi.fn(async () => new Response(toArrayBuffer(wasmBytes))),
        );
        const tiny = await PDFDocument.create();
        tiny.addPage([200, 120]);
        state.compactReplacementPdf = new Uint8Array(await tiny.save());
    });

    it('skips PDF.js open, render, and encode on text-only PDFs while advancing progress to completion', async () => {
        const pdf = await PDFDocument.create();
        const font = await pdf.embedFont(StandardFonts.Helvetica);
        for (let i = 1; i <= 5; i += 1) {
            const page = pdf.addPage([612, 792]);
            page.drawText(`Browser digital text page ${i}`, {
                x: 72,
                y: 700,
                size: 12,
                font,
            });
        }
        state.sourceBytes = new Uint8Array(await pdf.save());

        const {optimizeBrowserPdfAsCopy} = await import('@app/platform/browser-api/optimizeBrowserPdfAsCopy');
        const result = await optimizeBrowserPdfAsCopy(
            requireDocumentRef('/browser/source.pdf'),
            {preset: 'balancedScanned'},
            createRequestId('browser-opt-text'),
            undefined,
            {
                target: {
                    canceled: false,
                    fileName: 'text-optimized.pdf',
                    handle: null,
                },
            },
        );

        expect(result.outcome).toBe('not-smaller');
        expect(result.pageCount).toBe(5);
        expect(result.optimizedPages).toBe(0);
        expect(state.pdfjsOpenedCount).toBe(0);
        expect(state.renderedPageNumbers).toEqual([]);
        expect(state.combineCalls).toBe(0);
        for (let i = 1; i < state.progressEvents.length; i += 1) {
            expect(state.progressEvents[i]!.percent).toBeGreaterThanOrEqual(state.progressEvents[i - 1]!.percent);
        }
        expect(state.progressEvents.some((e) => e.phase === 'rendering' && e.processed === 5 && e.total === 5)).toBe(true);
        expect(state.progressEvents.some((e) => e.phase === 'assembling' && e.processed === 5 && e.total === 5)).toBe(true);
        expect(state.progressEvents.at(-1)?.phase).toBe('complete');
    });

    it('skips rasterization on typeset-photo pages yet still recompresses embedded photos', async () => {
        state.sourceBytes = new Uint8Array(await readFile(join(process.cwd(), 'tests/fixtures/optimize-typeset-photo.pdf')));

        const {optimizeBrowserPdfAsCopy} = await import('@app/platform/browser-api/optimizeBrowserPdfAsCopy');
        const result = await optimizeBrowserPdfAsCopy(
            requireDocumentRef('/browser/source.pdf'),
            {preset: 'balancedScanned'},
            createRequestId('browser-opt-photo'),
            undefined,
            {
                target: {
                    canceled: false,
                    fileName: 'photo-optimized.pdf',
                    handle: null,
                },
            },
        );

        expect(result.pageCount).toBe(1);
        expect(result.optimizedPages).toBe(1);
        expect(state.pdfjsOpenedCount).toBe(0);
        expect(state.renderedPageNumbers).toEqual([]);
        expect(state.combineCalls).toBe(0);
    });

    it('renders and encodes only eligible scan pages in a mixed PDF while preserving monotonic progress', async () => {
        const scanDoc = await PDFDocument.load(await readFile(join(process.cwd(), 'tests/fixtures/optimize-searchable-ccitt.pdf')));
        const mixed = await PDFDocument.create();
        const font = await mixed.embedFont(StandardFonts.Helvetica);
        const addText = (label: string) => {
            const page = mixed.addPage([612, 792]);
            page.drawText(label, {
                x: 72,
                y: 700,
                size: 12,
                font,
            });
        };
        addText('Digital page 1');
        const [scan1, scan2] = await mixed.copyPages(scanDoc, [0, 1]);
        mixed.addPage(scan1);
        addText('Digital page 3');
        mixed.addPage(scan2);
        addText('Digital page 5');
        state.sourceBytes = new Uint8Array(await mixed.save());

        const {optimizeBrowserPdfAsCopy} = await import('@app/platform/browser-api/optimizeBrowserPdfAsCopy');
        const result = await optimizeBrowserPdfAsCopy(
            requireDocumentRef('/browser/source.pdf'),
            {preset: 'balancedScanned'},
            createRequestId('browser-opt-mixed'),
            undefined,
            {
                target: {
                    canceled: false,
                    fileName: 'mixed-optimized.pdf',
                    handle: null,
                },
            },
        );

        expect(result.pageCount).toBe(5);
        expect(state.pdfjsOpenedCount).toBe(1);
        expect(state.renderedPageNumbers).toEqual([2, 4]);
        expect(state.combineCalls).toBe(2);
        for (let i = 1; i < state.progressEvents.length; i += 1) {
            expect(state.progressEvents[i]!.percent).toBeGreaterThanOrEqual(state.progressEvents[i - 1]!.percent);
        }
        expect(state.progressEvents.at(-1)?.phase).toBe('complete');
    });
    it('keeps custom settings and passes them to the image pass, then the lossless pass and the compacting rewrite', async () => {
        state.sourceBytes = new Uint8Array(await readFile(join(process.cwd(), 'tests/fixtures/optimize-typeset-photo.pdf')));

        const {optimizeBrowserPdfAsCopy} = await import('@app/platform/browser-api/optimizeBrowserPdfAsCopy');
        const result = await optimizeBrowserPdfAsCopy(
            requireDocumentRef('/browser/source.pdf'),
            {
                preset: 'custom',
                settings: {
                    maxDpi: 150,
                    imageScale: 0.75,
                    jpegQuality: 50,
                    colorMode: 'grayscale',
                    linearize: true,
                },
            },
            createRequestId('browser-opt-custom'),
            undefined,
            {
                target: {
                    canceled: false,
                    fileName: 'custom-optimized.pdf',
                    handle: null,
                },
            },
        );

        expect(state.recompressInstructions).toEqual([
            {
                targetDpi: 150,
                imageScale: 0.75,
                quality: 50,
                colorMode: 'grayscale',
                recompressFlateImages: true,
                stripThumbnails: false,
                maxByteRatio: 0.9,
                skipPages: [],
            },
            {
                losslessOnly: true,
                maxByteRatio: 1,
                skipPages: [],
            },
        ]);
        // The image pass appended a revision, so only a compacting rewrite may finish the copy.
        expect(state.finishCalls).toEqual([{compressStreams: true, linearize: true, requireRewrite: true}]);
        // Without that rewrite (this test's qpdf keeps its input) the appended copy is not smaller,
        // and the result still says how large it was and what changed.
        expect(result.outcome).toBe('not-smaller');
        expect(result.path).toBeNull();
        expect(result.optimizedBytes).toBeGreaterThanOrEqual(result.originalBytes!);
        expect(result.diagnostics).toMatchObject({
            replacedPages: 0,
            linearizeRequested: true,
            changedPageNumbers: [1],
        });
        expect(result.diagnostics!.recompressedImages + result.diagnostics!.flateConvertedImages).toBeGreaterThan(0);
    });

    it('runs a lossless preset as one lossless image pass and the compacting rewrite, rendering nothing', async () => {
        state.sourceBytes = new Uint8Array(await readFile(join(process.cwd(), 'tests/fixtures/optimize-typeset-photo.pdf')));

        const {optimizeBrowserPdfAsCopy} = await import('@app/platform/browser-api/optimizeBrowserPdfAsCopy');
        const result = await optimizeBrowserPdfAsCopy(
            requireDocumentRef('/browser/source.pdf'),
            {preset: 'lossless'},
            createRequestId('browser-opt-lossless'),
            undefined,
            {
                target: {
                    canceled: false,
                    fileName: 'lossless-optimized.pdf',
                    handle: null,
                },
            },
        );

        expect(state.classifyCalls).toBe(0);
        expect(state.pdfjsOpenedCount).toBe(0);
        expect(state.recompressInstructions).toEqual([{losslessOnly: true, maxByteRatio: 1, stripThumbnails: false}]);
        expect(state.finishCalls).toHaveLength(1);
        expect(state.finishCalls[0]).toMatchObject({compressStreams: true, linearize: false, requireRewrite: true});
        expect(result.pageCount).toBe(1);
        expect(result.diagnostics).toMatchObject({replacedPages: 0, recompressedImages: 0, flateConvertedImages: 0});
    });

    it('strips only thumbnails when lossless image rewrites are off', async () => {
        const pdf = await PDFDocument.create();
        pdf.addPage([200, 200]);
        pdf.addPage([200, 200]);
        pdf.addPage([200, 200]);
        state.sourceBytes = new Uint8Array(await pdf.save());

        const {optimizeBrowserPdfAsCopy} = await import('@app/platform/browser-api/optimizeBrowserPdfAsCopy');
        await optimizeBrowserPdfAsCopy(
            requireDocumentRef('/browser/source.pdf'),
            {preset: 'custom', settings: {mode: 'lossless', losslessImageOptimization: false, stripThumbnails: true}},
            createRequestId('browser-opt-thumbs'),
            undefined,
            {
                target: {
                    canceled: false,
                    fileName: 'thumbs-optimized.pdf',
                    handle: null,
                },
            },
        );

        expect(state.recompressInstructions).toEqual([{losslessOnly: true, maxByteRatio: 1, stripThumbnails: true, skipPages: [1, 2, 3]}]);
    });

    it('inspects a document by range for choosing a preset', async () => {
        state.sourceBytes = new Uint8Array(await readFile(join(process.cwd(), 'tests/fixtures/optimize-typeset-photo.pdf')));
        const {inspectBrowserPdfForOptimization} = await import('@app/platform/browser-api/optimizeBrowserPdfAsCopy');

        const inspection = await inspectBrowserPdfForOptimization(requireDocumentRef('/browser/source.pdf'));

        expect(inspection.fileBytes).toBe(state.sourceBytes.byteLength);
        expect(inspection.pageCount).toBe(1);
        expect(inspection.samplePageNumber).toBe(1);
        expect(inspection.imageSummary.imageCount).toBeGreaterThan(0);
        expect(inspection.bytesBreakdown.jpegImages).toBeGreaterThan(0);
        expect('format' in inspection).toBe(false);
    });
});
