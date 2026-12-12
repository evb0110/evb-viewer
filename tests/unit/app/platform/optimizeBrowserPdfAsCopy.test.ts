import {createHash} from 'node:crypto';
import {readFile} from 'node:fs/promises';
import {join} from 'node:path';
import {PDFDocument, StandardFonts} from 'pdf-lib';
import {beforeEach, describe, expect, it, vi} from 'vitest';
import type {IPdfOptimizeProgress} from '@contracts/electronApiDocuments';
import {requireDocumentRef} from '@contracts/documentRef';
import {createRequestId} from '@contracts/shared';
import {tryRunBrowserPageOpsWithWasm, isBrowserPageOpsWasmFailure} from '@app/platform/browser-api/tryRunBrowserPageOpsWithWasm';
import type {IRecompressImagesInstructions, IReplacePageImagesInstructions} from '@contracts/browserPageOpsWriters';
import type {TPdfViewerQuery} from '@contracts/pdfViewerData';

const NativeWebAssembly = WebAssembly;

const state = vi.hoisted(() => ({
    sourceBytes: new Uint8Array(),
    stored: new Map<string, Uint8Array>(),
    nextStored: 0,
    progressEvents: [] as IPdfOptimizeProgress[],
    renderedPageNumbers: [] as number[],
    documentOpenedCount: 0,
    combineCalls: 0,
    compactReplacementPdf: new Uint8Array(),
    classifyCalls: 0,
}));

/**
 * The worker's synchronous range reader over a Blob whose bytes are in hand, as `FileReaderSync` reads one: the
 * engine reads only slices of it.
 */
const syncBlobs = vi.hoisted(() => {
    class SyncBlob extends Blob {
        public constructor(public readonly content: Uint8Array) {
            super([content as Uint8Array<ArrayBuffer>]);
        }

        public override slice(start = 0, end = this.content.byteLength) {
            return new SyncBlob(this.content.subarray(start, end));
        }
    }
    class SyncReader {
        public readAsArrayBuffer(blob: Blob) {
            if (!(blob instanceof SyncBlob)) {
                throw new TypeError('The engine read a Blob it was not given');
            }
            return blob.content.slice().buffer;
        }
    }
    return {SyncBlob, SyncReader};
});

/** An image pass as the page-ops worker runs it: host-file operation 36 or 37 over Blobs, the revision in memory. */
async function runAppendedRevision(
    operation: 'recompressImagesFile' | 'replacePageImagesFile',
    source: Blob,
    attachments: Blob[],
    instructions: unknown,
) {
    const engine = await import('@app/platform/browser/pdfPageEngine');
    const {OPERATION_CODES} = await import('@contracts/browserPageOpsWasm.generated');
    const toSync = async (blob: Blob) => new syncBlobs.SyncBlob(new Uint8Array(await blob.arrayBuffer()));
    const request = {
        operation: OPERATION_CODES[operation],
        source: await toSync(source),
        attachments: await Promise.all(attachments.map(toSync)),
        instructions,
    };
    const sink = engine.createMemorySink(0);
    vi.stubGlobal('FileReaderSync', syncBlobs.SyncReader);
    try {
        const result = await engine.runAppendedRevisionFile(request, sink);
        if (isBrowserPageOpsWasmFailure(result)) {
            throw new Error(result.error.message);
        }
        return {status: 'written', ...result, data: sink.finish(result.length)!.slice(0, result.length)};
    } finally {
        vi.stubGlobal('FileReaderSync', undefined);
    }
}

// A store without files: each document holds the bytes its writer returns.
vi.mock('@app/platform/browserDocumentStore', () => ({
    browserDocumentStore: {
        readableRevision: async () => ({blob: new Blob([state.sourceBytes as Uint8Array<ArrayBuffer>]), token: 'rev-1'}),
        assertDocumentRevisionCurrent: async () => undefined,
        getSourceRef: async () => requireDocumentRef('/browser/source.pdf'),
        keepsFiles: async () => false,
        createStoredDocument: async (_name: string, bytes: Uint8Array) => {
            const ref = requireDocumentRef(`/browser/staged-${(state.nextStored += 1)}.pdf`);
            state.stored.set(ref, bytes);
            return ref;
        },
        rewrite: async (ref: string, _token: unknown, write: (source: Blob, output: string | null) => Promise<Uint8Array | undefined>) => {
            state.stored.set(ref, (await write(new Blob([]), null))!);
        },
        readableBlob: async (ref: string) => new Blob([state.stored.get(ref)! as Uint8Array<ArrayBuffer>]),
        remove: async (ref: string) => {
            state.stored.delete(ref);
        },
    },
}));

vi.mock('@app/platform/browser/browserStagedArtifact', () => ({
    createBrowserStoreStagedArtifact: async () => ({kind: 'staged'}),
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
    validateBrowserPdfFile: async () => ({
        isValid: true,
        exitCode: 0,
        warnings: [],
        errors: [],
    }),
}));

vi.mock('@app/platform/browser-api/browserSaveTargets', () => ({
    savePdfAsFromWorkingCopy: async () => requireDocumentRef('/browser/saved.pdf'),
}));

// This test's qpdf keeps its input: the rewrite is the document with every appended revision.
vi.mock('@app/platform/browser-api/browserQpdfEngineClient', () => ({
    runBrowserQpdfOptimizeRewrite: async (input: Blob) => {
        return {exitCode: 0, stdout: '', stderr: '', output: new Uint8Array(await input.arrayBuffer())};
    },
}));

vi.mock('@app/platform/browser-api/documentsMenuCapability', () => ({
    emitBrowserPdfOptimizeProgress: (progress: IPdfOptimizeProgress) => {
        state.progressEvents.push(progress);
    },
}));

vi.mock('@app/platform/browser-api/browserPageOpsWorkerClient', () => ({
    runBrowserPageOpsWorkerRequest: async (
        type: 'readViewerData' | 'decodePageImage',
        payload: {source: Blob; query?: TPdfViewerQuery; request?: unknown},
    ) => {
        if (type === 'readViewerData' && payload.query?.kind === 'document') {
            state.documentOpenedCount += 1;
        }
        const syncSource =
            payload.source instanceof syncBlobs.SyncBlob
                ? payload.source
                : new syncBlobs.SyncBlob(new Uint8Array(await payload.source.arrayBuffer()));
        vi.stubGlobal('FileReaderSync', syncBlobs.SyncReader);
        try {
            if (type === 'readViewerData') {
                return await tryRunBrowserPageOpsWithWasm('readViewerData', {source: syncSource, query: payload.query!});
            }
            return await tryRunBrowserPageOpsWithWasm('decodePageImage', {source: syncSource, request: payload.request as never});
        } finally {
            vi.stubGlobal('FileReaderSync', undefined);
        }
    },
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
    runBrowserPdfCombineWorkerRequest: async (_type: string, payload?: {wasmImagePreprocessing?: {pageSpecs?: unknown[]}}) => {
        state.combineCalls += 1;
        const pageCount = Math.max(1, payload?.wasmImagePreprocessing?.pageSpecs?.length ?? 1);
        if (pageCount === 1) {
            return {data: state.compactReplacementPdf};
        }
        const single = await PDFDocument.load(state.compactReplacementPdf);
        const multi = await PDFDocument.create();
        for (let i = 0; i < pageCount; i += 1) {
            const [copied] = await multi.copyPages(single, [0]);
            multi.addPage(copied);
        }
        return {data: new Uint8Array(await multi.save())};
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
    replacePdfPageImages: (source: Blob, replacementPdfs: Blob[], instructions: IReplacePageImagesInstructions) => {
        return runAppendedRevision('replacePageImagesFile', source, replacementPdfs, instructions);
    },
    recompressPdfImages: (source: Blob, instructions: IRecompressImagesInstructions) => {
        return runAppendedRevision('recompressImagesFile', source, [], instructions);
    },
    sha256PdfSourceFile: async (source: Blob) => ({
        sha256: createHash('sha256')
            .update(new Uint8Array(await source.arrayBuffer()))
            .digest('hex'),
        byteLength: source.size,
    }),
}));

function toArrayBuffer(data: Uint8Array): ArrayBuffer {
    const copy = new ArrayBuffer(data.byteLength);
    new Uint8Array(copy).set(data);
    return copy;
}

describe('optimizeBrowserPdfAsCopy preflight', () => {
    beforeEach(async () => {
        vi.clearAllMocks();
        state.stored = new Map();
        state.nextStored = 0;
        state.progressEvents = [];
        state.renderedPageNumbers = [];
        state.documentOpenedCount = 0;
        state.combineCalls = 0;
        state.classifyCalls = 0;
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

    it('skips document open, render, and encode on text-only PDFs while advancing progress to completion', async () => {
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
        expect(state.documentOpenedCount).toBe(0);
        expect(state.renderedPageNumbers).toEqual([]);
        expect(state.combineCalls).toBe(0);
        for (let i = 1; i < state.progressEvents.length; i += 1) {
            expect(state.progressEvents[i]!.percent).toBeGreaterThanOrEqual(state.progressEvents[i - 1]!.percent);
        }
        expect(state.progressEvents.some((e) => e.phase === 'rendering' && e.processed === 5 && e.total === 5)).toBe(true);
        expect(state.progressEvents.some((e) => e.phase === 'assembling' && e.processed === 5 && e.total === 5)).toBe(true);
        expect(state.progressEvents.at(-1)?.phase).toBe('complete');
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
        expect(state.documentOpenedCount).toBe(1);
        expect(state.renderedPageNumbers).toEqual([2, 4]);
        expect(state.combineCalls).toBe(1);
        // The engine replaced both scan pages, read by range, in one appended revision.
        expect(result.diagnostics).toMatchObject({replacedPages: 2, changedPageNumbers: [2, 4]});
        for (let i = 1; i < state.progressEvents.length; i += 1) {
            expect(state.progressEvents[i]!.percent).toBeGreaterThanOrEqual(state.progressEvents[i - 1]!.percent);
        }
        expect(state.progressEvents.at(-1)?.phase).toBe('complete');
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
