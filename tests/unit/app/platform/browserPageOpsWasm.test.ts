import { browserWasmPath } from '@app/platform/browser/browserWasmAssets';
import { createHash } from 'node:crypto';
import { readFile } from 'node:fs/promises';
import { join } from 'node:path';
import {
    PDFArray,
    PDFDict,
    PDFDocument,
    PDFHexString,
    degrees,
    decodePDFRawStream,
    drawObject,
    PDFName,
    PDFNumber,
    PDFRef,
    PDFRawStream,
    PDFString,
    rgb,
    StandardFonts,
} from 'pdf-lib';

import { beforeEach, describe, expect, it, vi } from 'vitest';
import * as v from 'valibot';
import type { IPageGeometry } from '@contracts/shared';
import type { TPdfViewerQuery } from '@contracts/pdfViewerData';
import { PDF_BOOKMARK_RECOVERY_ENTRY_SCHEMA } from '@contracts/pdfBookmarkEntry';
import { isBrowserPageOpsWasmFailure, type IPageMutationWorkerResult } from '@contracts/browserPageOpsWorker';
import type { IBrowserPageOpsWasmFailure } from '@app/platform/browser-api/tryRunBrowserPageOpsWithWasm';
import type { TPageStructureEdit } from '@app/platform/browser/pdfPageEngine';
import { decodeBrowserPdfAnnotationsOutput } from '@app/platform/browser-api/decodeBrowserPdfAnnotationsOutput';
import { PDF_ANNOTATION_PARSE_MAX_ENTRIES, PDF_ANNOTATION_PARSE_MAX_LINE_BYTES } from '@contracts/pdfAnnotationParseTypes';
import { normalizePdfNativeMutationSet } from '@contracts/nativePdfMutations';
import { requirePageIndex } from '@contracts/pageNumbers';
import { readPdfCatalogWithPdfjs } from '@tests/e2e/electron/helpers/fixtures';
import { decodePdfPageSizeRecord } from '@evb/scan-cleanup/core/policy/scanCleanupRasterPolicy';

const NativeWebAssembly = WebAssembly;

interface IPdfPageSummary {
    mediaBox: IPageGeometry['mediaBox'];
    cropBox: IPageGeometry['cropBox'];
    rotation: number;
}

function toArrayBuffer(data: Uint8Array): ArrayBuffer {
    const copy = new ArrayBuffer(data.byteLength);
    new Uint8Array(copy).set(data);
    return copy;
}

function assertSuccessfulWasmMutation(
    result: IPageMutationWorkerResult | IBrowserPageOpsWasmFailure | null,
): asserts result is IPageMutationWorkerResult {
    if (result === null || 'status' in result) {
        throw new Error('Expected successful browser page-ops WASM mutation');
    }
}

async function createPdf(options: { pageWidths: number[]; cropSecondPage?: boolean; rotateSecondPage?: boolean }) {
    const pdfDocument = await PDFDocument.create();
    for (const [index, width] of options.pageWidths.entries()) {
        const page = pdfDocument.addPage([width, 100 + index * 20]);
        if (index === 1 && options.cropSecondPage) {
            page.setCropBox(10, 12, width - 30, 80);
        }
        if (index === 1 && options.rotateSecondPage) {
            page.setRotation(degrees(90));
        }
    }

    return new Uint8Array(await pdfDocument.save());
}

async function createMetadataPdf() {
    const pdfDocument = await PDFDocument.create();
    const pages = [pdfDocument.addPage([200, 100]), pdfDocument.addPage([300, 100]), pdfDocument.addPage([400, 100])];
    const { context } = pdfDocument;
    const decimalLabels = context.register(
        context.obj({
            S: PDFName.of('D'),
            St: PDFNumber.of(1),
        }),
    );
    const romanLabels = context.register(
        context.obj({
            S: PDFName.of('R'),
            St: PDFNumber.of(1),
        }),
    );
    const pageLabels = context.register(context.obj({ Nums: [0, decimalLabels, 1, romanLabels] }));
    const outlineItem = context.register(
        context.obj({
            Title: PDFString.of('Page three'),
            Dest: [pages[2]!.ref, PDFName.of('Fit')],
        }),
    );
    const outlines = context.register(
        context.obj({
            Type: PDFName.of('Outlines'),
            First: outlineItem,
            Last: outlineItem,
            Count: PDFNumber.of(1),
        }),
    );
    (context.lookup(outlineItem) as PDFDict).set(PDFName.of('Parent'), outlines);
    pdfDocument.catalog.set(PDFName.of('PageLabels'), pageLabels);
    pdfDocument.catalog.set(PDFName.of('Outlines'), outlines);
    return new Uint8Array(await pdfDocument.save());
}

async function readPasswordProtectedPdf() {
    const encoded = await readFile(join(process.cwd(), 'tests/fixtures/electron/password-protected.pdf.b64'), 'utf8');
    return Uint8Array.from(Buffer.from(encoded.trim(), 'base64'));
}

function readOutlineDestination(pdfDocument: PDFDocument) {
    const outlines = pdfDocument.context.lookup(pdfDocument.catalog.get(PDFName.of('Outlines')) as PDFRef) as PDFDict;
    const first = pdfDocument.context.lookup(outlines.get(PDFName.of('First'))) as PDFDict;
    return (first.get(PDFName.of('Dest')) as PDFArray).get(0) as PDFRef;
}

/** A three-page PDF whose top-level outline items are the given dictionaries. */
async function createOutlinePdf(describeItems: (pdfDocument: PDFDocument, pages: PDFRef[]) => Array<Record<string, unknown>>) {
    const pdfDocument = await PDFDocument.create();
    const pages = [0, 1, 2].map(() => pdfDocument.addPage([200, 200]).ref);
    const definitions = describeItems(pdfDocument, pages);
    const outlines = pdfDocument.context.nextRef();
    const items = definitions.map(() => pdfDocument.context.nextRef());
    definitions.forEach((definition, index) =>
        pdfDocument.context.assign(
            items[index]!,
            pdfDocument.context.obj({
                ...definition,
                Parent: outlines,
                ...(index > 0 ? { Prev: items[index - 1] } : {}),
                ...(index + 1 < items.length ? { Next: items[index + 1] } : {}),
            }),
        ),
    );
    pdfDocument.context.assign(
        outlines,
        pdfDocument.context.obj({
            Type: PDFName.of('Outlines'),
            First: items[0],
            Last: items.at(-1),
            Count: items.length,
        }),
    );
    pdfDocument.catalog.set(PDFName.of('Outlines'), outlines);
    return pdfDocument.save();
}

/** Each top-level outline item's title, /Dest and /A as written, with the action's file specification resolved. */
async function readOutlineTargets(data: Uint8Array) {
    const pdfDocument = await PDFDocument.load(data);
    let item = pdfDocument.catalog.lookup(PDFName.of('Outlines'), PDFDict).lookupMaybe(PDFName.of('First'), PDFDict);
    const targets = [];
    while (item) {
        const action = item.lookupMaybe(PDFName.of('A'), PDFDict);
        targets.push({
            title: item.lookup(PDFName.of('Title'), PDFString, PDFHexString).decodeText(),
            dest: item.get(PDFName.of('Dest'))?.toString() ?? null,
            action: action && {
                kind: action.get(PDFName.of('S'))?.toString(),
                file: action.lookup(PDFName.of('F'))?.toString(),
                destination: action.get(PDFName.of('D'))?.toString(),
            },
        });
        item = item.lookupMaybe(PDFName.of('Next'), PDFDict);
    }
    return targets;
}

/** Reads the outline as the browser does, renames its first item and saves it. */
async function renameFirstBookmarkAndSave(data: Uint8Array) {
    const wasm = await loadWasmRunner();
    const catalog = await wasm.run('readCatalog', { source: new Blob([data.slice()]) });
    if (catalog === null || 'status' in catalog || !catalog.bookmarks) {
        throw new Error('Expected the browser page-ops catalog to read the outline');
    }
    const [first, ...rest] = v.parse(v.array(PDF_BOOKMARK_RECOVERY_ENTRY_SCHEMA), catalog.bookmarks);
    const saved = await wasm.append(data, {
        mutations: {
            bookmarks: {
                totalPages: 3,
                untitledLabel: 'Untitled',
                items: [
                    {
                        ...first!,
                        title: `${first!.title} renamed`,
                    },
                    ...rest,
                ],
            },
        },
        modifiedAt: 'D:20261012000000Z',
    });
    if ('status' in saved) {
        throw new Error(`Expected the bookmarks to save: ${saved.error.message}`);
    }
    return saved.data;
}

async function summarizePdf(data: Uint8Array): Promise<IPdfPageSummary[]> {
    const pdfDocument = await PDFDocument.load(data);
    return pdfDocument.getPages().map((page) => {
        const mediaBox = page.getMediaBox();
        const cropBox = page.getCropBox();
        const sameAsMedia = (['x', 'y', 'width', 'height'] as const).every((key) => cropBox[key] === mediaBox[key]);
        return {
            mediaBox,
            cropBox: sameAsMedia ? null : cropBox,
            rotation: page.getRotation().angle,
        };
    });
}

interface IRangeReadLog {
    /** Every `slice()` the engine's host took, as absolute byte ranges of the whole Blob. */
    slices: Array<{ start: number; end: number }>;
    wholeReads: number;
}

/**
 * A Blob read only by range, as `FileReaderSync` reads a slice of one in a worker: whole reads are refused and
 * counted, and every slice is logged. `readAt` supplies the bytes, so a multi-GiB document can be synthesized.
 */
class RangeBlob extends Blob {
    private readonly length: number;
    private readonly readAt: (start: number, end: number) => Uint8Array;
    public readonly log: IRangeReadLog;
    private readonly offset: number;

    public constructor(
        length: number,
        readAt: (start: number, end: number) => Uint8Array,
        log: IRangeReadLog = { slices: [], wholeReads: 0 },
        offset = 0,
    ) {
        super([]);
        this.length = length;
        this.readAt = readAt;
        this.log = log;
        this.offset = offset;
    }

    public override get size() {
        return this.length;
    }

    public override slice(start = 0, end = this.length) {
        const from = Math.max(0, Math.min(this.length, start));
        const to = Math.max(from, Math.min(this.length, end));
        this.log.slices.push({ start: this.offset + from, end: this.offset + to });
        return new RangeBlob(to - from, this.readAt, this.log, this.offset + from);
    }

    public read(): ArrayBuffer {
        return toArrayBuffer(this.readAt(this.offset, this.offset + this.length));
    }

    public override arrayBuffer(): Promise<ArrayBuffer> {
        this.log.wholeReads += 1;
        return Promise.reject(new Error('A range-backed scan raster must never read its document whole'));
    }
}

function rangeBlob(bytes: Uint8Array) {
    return new RangeBlob(bytes.byteLength, (start, end) => bytes.slice(start, end));
}

/** Lends the engine `FileReaderSync`, which only a worker has; it reads `RangeBlob` slices. */
function stubFileReaderSync() {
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
}

/** Loads the engine with a worker's range reader, as `browserPageOps.worker` runs it. */
async function loadRangeWasmRunner() {
    const wasm = await loadWasmRunner();
    stubFileReaderSync();
    return wasm;
}

/** The report `renderScanCleanupRasterFile` gives an exact page of this P6 PPM, whose header names its size. */
function renderedReportOf(ppm: Uint8Array, compatibility: 'exact' | 'near' = 'exact') {
    const header = /^P6\n(\d+) (\d+)\n255\n/u.exec(new TextDecoder().decode(ppm.subarray(0, 32)))!;
    return {
        status: 'rendered',
        format: 'ppm',
        width: Number(header[1]),
        height: Number(header[2]),
        compatibility,
        byteLength: ppm.byteLength,
    };
}

async function stubSuccessfulWasmFetch() {
    vi.stubGlobal('location', { href: 'https://viewer.test/workspace' });
    vi.stubGlobal('WebAssembly', NativeWebAssembly);
    const wasmBytes = await readFile(join(process.cwd(), 'public/wasm/evb-pdf-page-ops.wasm'));
    const fetchMock = vi.fn(async (url: string) => {
        const bytes = url.endsWith('/evb-pdf-tile.wasm') ? await readFile(join(process.cwd(), 'public/wasm/evb-pdf-tile.wasm')) : wasmBytes;
        return new Response(toArrayBuffer(bytes));
    });
    vi.stubGlobal('fetch', fetchMock);
    return fetchMock;
}

function createFailingPageOpsWasmExports(errorText: string) {
    const memory = new NativeWebAssembly.Memory({ initial: 1 });
    const error = new TextEncoder().encode(errorText);
    const errorPointer = 2048;
    let liveAllocation: {
        pointer: number;
        byteLength: number;
    } | null = null;
    let nextAllocationPointer = 1024;
    const alloc = vi.fn((byteLength: number) => {
        if (liveAllocation !== null) {
            return 0;
        }
        const pointer = nextAllocationPointer;
        nextAllocationPointer = 1024;
        liveAllocation = {
            pointer,
            byteLength,
        };
        return pointer;
    });
    const free = vi.fn((pointer: number, byteLength: number) => {
        if (liveAllocation?.pointer === pointer && liveAllocation.byteLength === byteLength) {
            liveAllocation = null;
        }
    });
    const run = vi.fn((_pointer: number, _length: number) => {
        new Uint8Array(memory.buffer, errorPointer, error.byteLength).set(error);
        return -7;
    });

    return {
        exports: {
            memory,
            evb_wasm_request_allocation_abi_version: vi.fn(() => 1),
            evb_pdf_page_ops_alloc: alloc,
            evb_pdf_page_ops_free: free,
            evb_pdf_page_ops_run: run,
            evb_pdf_page_ops_output_ptr: vi.fn(() => 0),
            evb_pdf_page_ops_output_len: vi.fn(() => 0),
            evb_pdf_page_ops_error_ptr: vi.fn(() => errorPointer),
            evb_pdf_page_ops_error_len: vi.fn(() => error.byteLength),
        },
        alloc,
        free,
        run,
        setNextAllocationPointer(pointer: number) {
            nextAllocationPointer = pointer;
        },
    };
}

/** The engine's file imports over PDFs held in memory: each document is a source, the output a growing buffer. */
async function runPageStructureInMemory(
    module: typeof import('@app/platform/browser/pdfPageEngine'),
    edit: TPageStructureEdit,
    documents: Uint8Array[],
) {
    let output = new Uint8Array(1024);
    const slice = (bytes: Uint8Array, at: number, length: number) => {
        if (at + length > bytes.byteLength) {
            throw new Error('Read past the end');
        }
        return bytes.subarray(at, at + length);
    };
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
    const result = await module.runPageStructureEdit(edit, {
        sources: documents.map((document) => ({
            size: document.byteLength,
            read: (into, at) => into.set(slice(document, at, into.byteLength)),
        })),
        sink,
        async copy(copies) {
            for (const { source, from, length, at } of copies) {
                sink.write(slice(documents[source]!, from, length), at);
            }
        },
    });
    return isBrowserPageOpsWasmFailure(result)
        ? result
        : {
              data: output.slice(0, result.length),
              pageCount: result.pageCount,
          };
}

async function loadWasmRunner() {
    vi.resetModules();
    vi.unstubAllGlobals();
    const fetchMock = await stubSuccessfulWasmFetch();
    const module = await import('@app/platform/browser-api/tryRunBrowserPageOpsWithWasm');
    const engine = await import('@app/platform/browser/pdfPageEngine');
    return {
        fetchMock,
        run: module.tryRunBrowserPageOpsWithWasm,
        append: engine.appendPdfMutationsToBytes,
        structure: (edit: TPageStructureEdit, documents: Uint8Array[]) => runPageStructureInMemory(engine, edit, documents),
    };
}

async function loadCoreWithWasm() {
    vi.resetModules();
    vi.unstubAllGlobals();
    const fetchMock = await stubSuccessfulWasmFetch();
    const core = await import('@app/platform/browser-api/browserPageOpsCore');
    return {
        ...core,
        fetchMock,
    };
}

/**
 * An image pass as `browserPageOps.worker` runs it: host-file operation 36 or 37 over `source` and its
 * attachments, each a `RangeBlob` read only by range, with the appended revision kept in a memory sink.
 */
async function runAppendedRevision(
    operation: 'recompressImagesFile' | 'replacePageImagesFile',
    source: Uint8Array,
    instructions: unknown,
    attachments: Uint8Array[] = [],
) {
    await loadRangeWasmRunner();
    const engine = await import('@app/platform/browser/pdfPageEngine');
    const { OPERATION_CODES } = await import('@contracts/browserPageOpsWasm.generated');
    const document = rangeBlob(source);
    const sink = engine.createMemorySink(0);
    const result = await engine.runAppendedRevisionFile(
        {
            operation: OPERATION_CODES[operation],
            source: document,
            attachments: attachments.map(rangeBlob),
            instructions,
        },
        sink,
    );
    expect(document.log.wholeReads).toBe(0);
    if (isBrowserPageOpsWasmFailure(result)) {
        return result;
    }
    return { ...result, data: sink.finish(result.length)!.slice(0, result.length) };
}

function requireAppended<T>(result: T | IBrowserPageOpsWasmFailure) {
    if (isBrowserPageOpsWasmFailure(result)) {
        throw new Error(result.error.message);
    }
    return result;
}

describe('browser page-ops WASM fast path', () => {
    beforeEach(() => {
        vi.resetModules();
        vi.clearAllMocks();
        vi.restoreAllMocks();
        vi.unstubAllGlobals();
    });

    it('renders each admitted single-page slice through the shipped tile WASM, preserving visibility, AP placement and the device matrix', async () => {
        const document = await PDFDocument.create();
        const page = document.addPage([200, 100]);
        const { context } = document;
        const red = context.register(context.flateStream('1 0 0 rg 0 0 200 100 re f 0.5 0 0 0.5 0 0 cm'));
        page.node.set(PDFName.of('Contents'), red);
        const appearance = context.register(
            context.flateStream('0 1 0 rg -4 0 10 10 re f', {
                Type: 'XObject',
                Subtype: 'Form',
                BBox: [-4, 0, 6, 10],
                Matrix: [0, 1, -1, 0, 50, 30],
            }),
        );
        const annot = (left: number, flags: number) =>
            context.register(
                context.obj({
                    Type: 'Annot',
                    Subtype: 'Square',
                    Rect: [left, 10, left + 40, 50],
                    F: flags,
                    AP: { N: appearance },
                }),
            );
        const visible = annot(20, 0);
        page.node.set(PDFName.of('Annots'), context.obj([visible, annot(80, 36), annot(140, 6)]));
        const source = rangeBlob(await document.save());
        const wasm = await loadRangeWasmRunner();
        async function draw(intent: 'display' | 'print' | 'none', hiddenAnnotationIds?: string[], annotationId?: string) {
            const result = await wasm.run('decodePageImage', {
                source,
                request: {
                    pageNumber: 1,
                    width: 180,
                    height: 90,
                    matrix: [1, 0, 0, -1, -10, 95],
                    opaque: !annotationId,
                    intent,
                    ...(hiddenAnnotationIds ? { hiddenAnnotationIds } : {}),
                    ...(annotationId ? { annotationId } : {}),
                },
            });
            if (!result || isBrowserPageOpsWasmFailure(result) || !result.pixels) {
                throw new Error(JSON.stringify(result));
            }
            const pixels = result.pixels;
            return [30, 90, 150].map((x) => [...pixels.slice(4 * (60 * 180 + x), 4 * (60 * 180 + x + 1))]);
        }
        const green = [0, 255, 0, 255];
        const redPixel = [255, 0, 0, 255];
        expect(await draw('display')).toEqual([green, redPixel, redPixel]);
        expect(await draw('print')).toEqual([redPixel, green, redPixel]);
        expect(await draw('none')).toEqual([redPixel, redPixel, redPixel]);
        const id = String(visible.objectNumber) + 'R';
        expect(await draw('display', [id])).toEqual([redPixel, redPixel, redPixel]);
        expect(await draw('display', [], id)).toEqual([green, [0, 0, 0, 0], [0, 0, 0, 0]]);
        expect(source.log.wholeReads).toBe(0);
        expect(wasm.fetchMock).toHaveBeenCalledTimes(2);
    });

    it('renders gradients, patterns, soft masks, clipped rotated Forms and Type 3 glyphs through the real range and tile modules', async () => {
        const source = rangeBlob(await readFile(join(process.cwd(), 'tests/fixtures/viewer/compound-paint.pdf')));
        const wasm = await loadRangeWasmRunner();
        for (const pageNumber of [1, 2, 3, 4, 5]) {
            const result = await wasm.run('decodePageImage', {
                source,
                request: {
                    pageNumber,
                    width: 700,
                    height: 850,
                    matrix: [1, 0, 0, -1, 0, 800],
                    intent: 'display',
                    opaque: true,
                },
            });
            if (!result || isBrowserPageOpsWasmFailure(result) || !result.pixels) {
                throw new Error(JSON.stringify(result));
            }
            const pixels = result.pixels;
            expect(pixels.length).toBe(700 * 850 * 4);
            let ink = 0;
            for (let i = 0; i < pixels.length; i += 4) {
                if (pixels[i]! < 240 || pixels[i + 1]! < 240 || pixels[i + 2]! < 240) {
                    ink++;
                }
            }
            expect(ink, 'page ' + String(pageNumber)).toBeGreaterThan(100);
        }
        expect(source.log.wholeReads).toBe(0);
    });

    it('compiles full page streams by range and never presents a partial display list as a blank or complete page', async () => {
        const document = await PDFDocument.create();
        const { context } = document;
        const addPage = (...streams: string[]) => {
            const page = document.addPage([200, 100]);
            if (streams.length > 0) {
                page.node.set(PDFName.of('Contents'), context.obj(streams.map((stream) => context.register(context.flateStream(stream)))));
            }
            return page;
        };
        const red = '1 0 0 rg 12 20 100 30 re f';
        addPage(red);
        addPage();
        addPage(red, 'BT /F1 12 Tf (text) Tj ET');
        addPage(red).node.set(
            PDFName.of('Annots'),
            context.obj([context.register(context.obj({ Subtype: 'Square', Rect: [0, 0, 50, 50] }))]),
        );
        addPage(red, 'unknown');
        addPage(red, '@ 0 0 30 100 re f');
        addPage('q 2 0 0 2 10 5 cm', red + ' Q');
        addPage(red).node.set(PDFName.of('Annots'), context.obj([]));
        addPage(red).node.set(PDFName.of('Annots'), context.register(context.obj([])));
        const source = rangeBlob(await document.save());
        const wasm = await loadRangeWasmRunner();
        const read = (pageNumber: number) => wasm.run('readPageDisplayList', { source, pageNumber });
        const painted = (coords: number[]) => ({
            commands: [
                { op: 'setFillColor', rgb: [255, 0, 0] },
                { op: 'paint', path: { ops: [3], coords }, fill: 'nonzero' },
            ],
        });
        await expect(read(1)).resolves.toEqual(painted([12, 20, 100, 30]));
        await expect(read(2)).resolves.toEqual({ commands: [] });
        for (const pageNumber of [3, 4, 5, 6]) {
            await expect(read(pageNumber)).resolves.toEqual({ commands: null });
        }
        await expect(read(7)).resolves.toEqual(painted([34, 45, 200, 60]));
        await expect(read(8)).resolves.toEqual(painted([12, 20, 100, 30]));
        await expect(read(9)).resolves.toEqual(painted([12, 20, 100, 30]));
        expect(source.log.wholeReads).toBe(0);
        expect(source.log.slices.length).toBeGreaterThan(0);
    });

    it('reads page references, inherited geometry, labels and named destinations by range', async () => {
        const document = await PDFDocument.create();
        const { context, catalog } = document;
        document.addPage();
        const second = document.addPage([200, 100]);
        second.setCropBox(10, 20, 130, 40);
        second.setRotation(degrees(90));
        second.node.set(PDFName.of('UserUnit'), PDFNumber.of(2));
        catalog.set(PDFName.of('PageLabels'), context.obj({ Nums: [0, { S: 'r', P: PDFString.of('front-') }, 1, { S: 'D', St: 7 }] }));
        const key = PDFHexString.fromText('עמוד');
        const leaf = context.register(context.obj({ Names: [key, { D: [second.ref, 'XYZ', null, 45, 1.25] }] }));
        catalog.set(PDFName.of('Names'), context.obj({ Dests: { Kids: [leaf] } }));
        const source = rangeBlob(await document.save());
        const wasm = await loadRangeWasmRunner();
        const query = (query: TPdfViewerQuery) => wasm.run('readViewerData', { source, query });
        const ref = { num: second.ref.objectNumber, gen: second.ref.generationNumber };
        await expect(query({ kind: 'document' })).resolves.toEqual({
            kind: 'document',
            pageCount: 2,
            hasLabels: true,
            hasDestinations: true,
        });
        await expect(query({ kind: 'page', pageNumber: 2 })).resolves.toEqual({
            kind: 'page',
            pageNumber: 2,
            ref,
            view: [10, 20, 140, 60],
            rotation: 90,
            userUnit: 2,
            hasAnnotations: false,
            hasStructure: false,
        });
        await expect(query({ kind: 'labels' })).resolves.toEqual({ kind: 'labels', labels: ['front-i', '7'] });
        await expect(query({ kind: 'pageIndex', ref })).resolves.toEqual({ kind: 'pageIndex', pageIndex: 1 });
        await expect(query({ kind: 'pageIndex', ref: { ...ref, gen: 5 } })).resolves.toEqual({ kind: 'pageIndex', pageIndex: null });
        await expect(query({ kind: 'destination', name: 'עמוד' })).resolves.toEqual({
            kind: 'destination',
            destination: [ref, { name: 'XYZ' }, null, 45, 1.25],
        });
        await expect(query({ kind: 'destination', name: 'missing' })).resolves.toEqual({ kind: 'destination', destination: null });
        expect(source.log.wholeReads).toBe(0);
    });

    it('keeps marked text and its position on a page that requires annotation compositing', async () => {
        const document = await PDFDocument.create();
        const { context } = document;
        const page = document.addPage([200, 100]);
        const font = context.register(context.obj({ Type: 'Font', Subtype: 'Type1', BaseFont: 'Helvetica' }));
        document.catalog.set(PDFName.of('Lang'), context.register(PDFString.of('en')));
        page.node.set(
            PDFName.of('Resources'),
            context.obj({ Font: { F1: font }, Properties: { Text: context.register(context.obj({ MCID: 7 })) } }),
        );
        page.node.set(
            PDFName.of('Contents'),
            context.register(context.flateStream('/P /Text BDC BT /F1 10 Tf 12 30 Td (Hello) Tj ET EMC')),
        );
        page.node.set(PDFName.of('Annots'), context.obj([context.register(context.obj({ Subtype: 'Square', Rect: [10, 20, 30, 40] }))]));
        const source = rangeBlob(await document.save());
        const wasm = await loadRangeWasmRunner();
        const query = (query: TPdfViewerQuery) => wasm.run('readViewerData', { source, query });
        await expect(query({ kind: 'page', pageNumber: 1 })).resolves.toMatchObject({ hasAnnotations: true });
        await expect(query({ kind: 'text', pageNumber: 1, options: { includeMarkedContent: true } })).resolves.toMatchObject({
            kind: 'text',
            content: {
                lang: 'en',
                items: [
                    { type: 'beginMarkedContentProps', id: `p${page.ref.objectNumber}R_mc7` },
                    { str: 'Hello', transform: [10, 0, 0, 10, 12, 30] },
                    { type: 'endMarkedContent' },
                ],
            },
        });
        // A Square without a normal appearance adds no text and must not
        // make the page unavailable to catalog or OCR probes.
        await expect(query({ kind: 'text', pageNumber: 1, options: { includeAnnotationText: true } })).resolves.toMatchObject({
            kind: 'text',
            content: { lang: 'en', items: [{ str: 'Hello', transform: [10, 0, 0, 10, 12, 30] }] },
        });
        page.node.set(PDFName.of('Annots'), context.obj(42));
        const malformed = rangeBlob(await document.save());
        await expect(
            wasm.run('readViewerData', {
                source: malformed,
                query: { kind: 'text', pageNumber: 1, options: { includeAnnotationText: true } },
            }),
        ).resolves.toEqual({ kind: 'unsupported' });
        expect(malformed.log.wholeReads).toBe(0);
        expect(source.log.wholeReads).toBe(0);
    });

    it('uses the same compact references for native page structure and extracted marked text', async () => {
        const source = rangeBlob(new Uint8Array(await readFile(join(process.cwd(), 'tests/fixtures/pdf-text/tagged-prose-table.pdf'))));
        const wasm = await loadRangeWasmRunner();
        const tree = await wasm.run('readViewerData', { source, query: { kind: 'structure', pageNumber: 1 } });
        const text = await wasm.run('readViewerData', {
            source,
            query: { kind: 'text', pageNumber: 1, options: { includeMarkedContent: true } },
        });
        expect(tree).toMatchObject({ kind: 'structure', tree: { role: 'Root', children: [{ role: 'Table' }] } });
        expect(text).toMatchObject({ kind: 'text' });
        const owned = Array.from(JSON.stringify(tree).matchAll(/"id":"(p\d+R\d*_mc\d+)"/gu), (match) => match[1]);
        const marked = Array.from(JSON.stringify(text).matchAll(/"id":"(p\d+R\d*_mc\d+)"/gu), (match) => match[1]);
        expect(owned).toEqual(Array.from({ length: 24 }, (_, index) => `p5R_mc${index}`));
        expect(marked).toEqual(expect.arrayContaining(owned));
        expect(source.log.wholeReads).toBe(0);
    });

    it('reads a real annotation link, rejects active actions and keeps appearances out of the metadata response', async () => {
        const source = rangeBlob(
            new Uint8Array(
                await readFile(join(process.cwd(), 'tests/fixtures/electron/interop/synthetic-annotation-interoperability.pdf')),
            ),
        );
        const wasm = await loadRangeWasmRunner();
        await expect(
            wasm.run('readViewerData', { source, query: { kind: 'annotations', pageNumber: 1, intent: 'display' } }),
        ).resolves.toMatchObject({
            kind: 'annotations',
            annotations: expect.arrayContaining([
                expect.objectContaining({
                    id: '23R',
                    subtype: 'Link',
                    url: 'https://example.com/evb-interop-corpus',
                    rect: [390, 680, 540, 705],
                    hasAppearance: false,
                }),
            ]),
        });
        expect(source.log.wholeReads).toBe(0);
        const doc = await PDFDocument.create();
        const page = doc.addPage([200, 100]);
        page.node.set(
            PDFName.of('Annots'),
            doc.context.obj([
                doc.context.register(
                    doc.context.obj({
                        Subtype: 'Link',
                        Rect: [1, 1, 30, 30],
                        A: { S: 'JavaScript', JS: PDFString.of('app.alert(1)') },
                    }),
                ),
            ]),
        );
        const result = await wasm.run('readViewerData', {
            source: rangeBlob(await doc.save()),
            query: { kind: 'annotations', pageNumber: 1, intent: 'any' },
        });
        expect(result).toMatchObject({ kind: 'annotations' });
        expect(JSON.stringify(result)).not.toMatch(/JavaScript|alert|action|url/u);
    });

    it('reuses glyph outlines and advances over invisible text and TJ adjustments', async () => {
        const document = await PDFDocument.create();
        const { context } = document;
        const font = context.register(context.obj({ Type: 'Font', Subtype: 'Type1', BaseFont: 'Helvetica' }));
        const page = document.addPage([200, 100]);
        page.node.set(PDFName.of('Resources'), context.obj({ Font: { F1: font } }));
        page.node.set(
            PDFName.of('Contents'),
            context.register(context.flateStream('BT /F1 10 Tf 1 0 0 1 12 30 Tm [(AA) 120 (A)] TJ 3 Tr (A) Tj 0 Tr (A) Tj ET')),
        );
        const source = rangeBlob(await document.save());
        const wasm = await loadRangeWasmRunner();
        const result = await wasm.run('readPageDisplayList', { source, pageNumber: 1 });
        if (!result || !('commands' in result) || !result.commands) {
            throw new Error('Expected a complete glyph display list');
        }
        expect(result.commands.filter((entry) => entry.op === 'defineGlyph')).toHaveLength(1);
        const draws = result.commands.filter((entry) => entry.op === 'drawGlyph');
        expect(draws.map((entry) => entry.index)).toEqual([0, 0, 0, 0]);
        expect(draws.map((entry) => entry.matrix.slice(4))).toEqual([12, 18.67, 24.14, 37.48].map((x) => [expect.closeTo(x, 4), 30]));
        expect(source.log.wholeReads).toBe(0);
    });

    it('binds an image to the correct Form resource dictionary and refuses unbalanced or recursive Forms', async () => {
        const document = await PDFDocument.create();
        const { context } = document;
        const image = (values: number[]) =>
            context.register(
                context.flateStream(new Uint8Array(values), {
                    Type: 'XObject',
                    Subtype: 'Image',
                    Width: 1,
                    Height: 1,
                    ColorSpace: 'DeviceRGB',
                    BitsPerComponent: 8,
                }),
            );
        const outer = image([255, 0, 0]);
        const inner = image([0, 255, 0]);
        for (const program of ['/Im0 Do', 'Q', '/Fm Do']) {
            const page = document.addPage([200, 100]);
            const form = context.nextRef();
            context.assign(
                form,
                context.flateStream(program, {
                    Type: 'XObject',
                    Subtype: 'Form',
                    BBox: [0, 0, 1, 1],
                    Matrix: [3, 0, 0, 4, 10, 5],
                    Resources: { XObject: { Im0: inner, ...(program === '/Fm Do' ? { Fm: form } : {}) } },
                }),
            );
            page.node.set(PDFName.of('Resources'), context.obj({ XObject: { Im0: outer, Fm: form } }));
            page.node.set(PDFName.of('Contents'), context.register(context.flateStream('/Im0 Do /Fm Do /Im0 Do')));
        }
        const source = rangeBlob(await document.save());
        const wasm = await loadRangeWasmRunner();
        const read = (pageNumber: number) => wasm.run('readPageDisplayList', { source, pageNumber });
        const result = await read(1);
        if (!result || !('commands' in result) || !result.commands) {
            throw new Error('Expected a complete Form display list');
        }
        expect(result.commands.map((entry) => entry.op)).toEqual(['image', 'save', 'paint', 'image', 'restore', 'image']);
        expect(result.commands.filter((entry) => entry.op === 'image')).toMatchObject([
            { resource: 'Im0', matrix: [1, 0, 0, 1, 0, 0] },
            { resource: 'Fm/Im0', matrix: [3, 0, 0, 4, 10, 5] },
            { resource: 'Im0', matrix: [1, 0, 0, 1, 0, 0] },
        ]);
        const decode = (resource: string) =>
            wasm.run('decodePageImage', { source, request: { resource, pageNumber: 1, width: 1, height: 1 } });
        await expect(decode('Im0')).resolves.toEqual({ pixels: new Uint8Array([255, 0, 0, 255]) });
        await expect(decode('Fm/Im0')).resolves.toEqual({ pixels: new Uint8Array([0, 255, 0, 255]) });
        await expect(decode('Fm/Fm/Im0')).resolves.toEqual({ pixels: null });
        await expect(read(2)).resolves.toEqual({ commands: null });
        await expect(read(3)).resolves.toEqual({ commands: null });
        expect(source.log.wholeReads).toBe(0);
    });

    it.each(['rotate', 'crop', 'removeCrop'] as const)('preserves the signed historical revision for browser %s', async (operation) => {
        const data = new Uint8Array(await readFile(join(process.cwd(), 'tests/fixtures/electron/pdf-preservation/signed.pdf')));
        const wasm = await loadWasmRunner();
        const result =
            operation === 'rotate'
                ? await wasm.append(data, {
                      mutations: {
                          pageRotations: [
                              {
                                  pageIndex: requirePageIndex(0),
                                  angle: 90,
                              },
                          ],
                      },
                      modifiedAt: 'D:20261012000000Z',
                  })
                : operation === 'crop'
                  ? await wasm.append(data, {
                        mutations: {
                            pageCrops: [
                                {
                                    pageIndex: requirePageIndex(0),
                                    top: 4,
                                    bottom: 6,
                                    left: 8,
                                    right: 10,
                                },
                            ],
                        },
                        modifiedAt: 'D:20261012000000Z',
                    })
                  : await wasm.append(data, {
                        mutations: { pageCropRemovals: [requirePageIndex(0)] },
                        modifiedAt: 'D:20261012000000Z',
                    });
        assertSuccessfulWasmMutation(result);
        expect(result.data.subarray(0, data.length)).toEqual(data);
        const original = await PDFDocument.load(data);
        const saved = await PDFDocument.load(result.data);
        const signatures = (pdf: PDFDocument) =>
            pdf.context.enumerateIndirectObjects().flatMap(([, object]) => {
                if (!(object instanceof PDFDict) || !object.has(PDFName.of('ByteRange'))) {
                    return [];
                }
                return [[String(object.get(PDFName.of('ByteRange'))), String(object.get(PDFName.of('Contents')))]];
            });
        expect(signatures(saved)).toEqual(signatures(original));
        expect(signatures(saved)).toHaveLength(1);
        if (operation === 'rotate') {
            expect(saved.getPage(0).getRotation().angle).toBe(90);
        }
        if (operation === 'crop') {
            expect(saved.getPage(0).getCropBox()).toEqual({
                x: 8,
                y: 6,
                width: 102,
                height: 110,
            });
        }
    });

    it.each(['deletePages', 'extractPages'] as const)('removes discarded form values from saved %s bytes', async (operation) => {
        const data = new Uint8Array(await readFile(join(process.cwd(), 'tests/fixtures/electron/pdf-preservation/forms.pdf')));
        const wasm = await loadWasmRunner();
        const result =
            operation === 'deletePages'
                ? await wasm.structure({ kind: 'delete', pages: [2] }, [data])
                : await wasm.structure({ kind: 'extract', pages: [1] }, [data]);
        assertSuccessfulWasmMutation(result);
        const output = await PDFDocument.load(result.data);
        expect(output.getPageCount()).toBe(1);
        expect(
            output
                .getForm()
                .getFields()
                .map((field) => field.getName()),
        ).toEqual(['retained']);
        expect(output.getForm().getTextField('retained').getText()).toBe('VISIBLE');
        const strings: string[] = [];
        const visit = (object: unknown): void => {
            if (object instanceof PDFString || object instanceof PDFHexString) {
                strings.push(object.decodeText());
            } else if (object instanceof PDFDict) {
                object.values().forEach(visit);
            } else if (object instanceof PDFArray) {
                object.asArray().forEach(visit);
            } else if (object instanceof PDFRawStream) {
                visit(object.dict);
            }
        };
        output.context.enumerateIndirectObjects().forEach(([, object]) => visit(object));
        expect(strings).not.toContain('REMOVED-SECRET');
        expect(strings).not.toContain('removed');
    });

    it('keeps shared field values and reciprocal widget membership after subset and reorder saves', async () => {
        const data = new Uint8Array(await readFile(join(process.cwd(), 'tests/fixtures/electron/pdf-preservation/shared-field.pdf')));
        const original = await PDFDocument.load(data);
        const [originalField] = original.getForm().getFields();
        if (!originalField) {
            throw new Error('Shared field fixture is empty');
        }
        const name = originalField.getName();
        const value = original.getForm().getTextField(name).getText();
        const wasm = await loadWasmRunner();
        for (const operation of ['extractPages', 'deletePages', 'reorderPages'] as const) {
            const result =
                operation === 'reorderPages'
                    ? await wasm.structure({ kind: 'reorder', pages: [2, 1] }, [data])
                    : await wasm.structure(
                          { kind: operation === 'extractPages' ? 'extract' : 'delete', pages: [operation === 'extractPages' ? 1 : 2] },
                          [data],
                      );
            assertSuccessfulWasmMutation(result);
            const saved = await PDFDocument.load(result.data);
            const fields = saved.getForm().getFields();
            expect(fields.map((field) => field.getName())).toEqual([name]);
            expect(saved.getForm().getTextField(name).getText()).toBe(value);
            const field = fields[0]!;
            const kids = field.acroField.dict.lookup(PDFName.of('Kids'), PDFArray).asArray();
            expect(kids).toHaveLength(operation === 'reorderPages' ? 2 : 1);
            kids.forEach((kid, index) => {
                const widget = saved.context.lookup(kid, PDFDict);
                const page = saved.getPage(operation === 'reorderPages' ? 1 - index : 0);
                expect(String(widget.get(PDFName.of('Parent')))).toBe(String(field.ref));
                expect(String(widget.get(PDFName.of('P')))).toBe(String(page.ref));
                expect(page.node.Annots()?.asArray().map(String)).toContain(String(kid));
            });
        }
    });

    it('returns a reopenable source-free text appearance and its native fit', async () => {
        const { run } = await loadWasmRunner();
        const result = await run('textBoxAppearance', {
            page: {
                view: [0, 0, 200, 100],
                rotation: 0,
                userUnit: 1,
            },
            textBoxes: [
                {
                    textBox: {
                        pageIndex: requirePageIndex(0),
                        stableKey: 'browser-appearance',
                        text: 'Browser café',
                        rect: [10, 10, 90, 40],
                        rotation: 0,
                        fontSize: 18,
                        color: [17, 24, 39],
                    },
                    source: {
                        version: 1,
                        rawRD: [1, 2, 7, 12],
                        borderWidth: 0,
                        staleFill: false,
                    },
                },
            ],
        });
        if (!result || 'status' in result) {
            throw new Error(`Expected source-free appearance: ${JSON.stringify(result)}`);
        }
        expect(result.textBoxes).toHaveLength(1);
        expect(result.textBoxes[0]).toMatchObject({ stableKey: 'browser-appearance' });
        expect(result.textBoxes[0]!.fittedFontSize).toBeGreaterThan(0);
        const pdf = await PDFDocument.load(result.data);
        const annotation = pdf.getPage(0).node.Annots()!.lookup(0, PDFDict);
        expect(annotation.lookup(PDFName.of('Contents'), PDFString, PDFHexString).decodeText()).toBe('Browser café');
        expect(annotation.lookup(PDFName.of('AP'), PDFDict).lookup(PDFName.of('N'))).toBeInstanceOf(PDFRawStream);
    });

    it('restores the original appearance from separate source bytes after an intervening save', async () => {
        const original = await PDFDocument.create();
        const page = original.addPage([200, 100]);
        const font = original.context.register(
            original.context.obj({
                Type: 'Font',
                Subtype: 'Type1',
                BaseFont: 'Times-Italic',
            }),
        );
        const appearance = original.context.register(
            original.context.flateStream('BT /F1 12 Tf 0 0 0 rg 2 10 Td (Original) Tj ET', {
                Type: 'XObject',
                Subtype: 'Form',
                BBox: [0, 0, 120, 30],
                Resources: { Font: { F1: font } },
            }),
        );
        const annotation = original.context.register(
            original.context.obj({
                Type: 'Annot',
                Subtype: 'FreeText',
                Rect: [10, 40, 130, 70],
                NM: PDFString.of('original-box'),
                Contents: PDFString.of('Original'),
                DA: PDFString.of('/F1 12 Tf 0 0 0 rg'),
                AP: { N: appearance },
                F: 4,
            }),
        );
        page.node.set(PDFName.of('Annots'), original.context.obj([annotation]));
        const source = new Uint8Array(await original.save());
        const mutation = {
            stableKey: 'original-box',
            annotationId: annotation.toString(),
            pageIndex: 0,
            text: 'Changed',
            rect: [10, 40, 130, 70],
            rotation: 0,
            fontSize: 12,
            color: [0, 0, 0],
        };
        const wasm = await loadWasmRunner();
        const edited = await wasm.append(source, {
            mutations: normalizePdfNativeMutationSet({ textBoxes: [mutation] }, 'Browser appearance edit'),
            modifiedAt: 'D:20261016000000Z',
        });
        if ('status' in edited) {
            throw new Error('Expected the text edit to save');
        }
        const restore = normalizePdfNativeMutationSet(
            {
                originalAppearanceSource: 'browser://documents/original-appearance',
                textBoxes: [
                    {
                        ...mutation,
                        text: 'Original',
                        originalAppearance: { sourceAnnotationId: annotation.toString() },
                    },
                ],
            },
            'Browser original appearance restore',
        );
        // The original appearance is read by range from its own document.
        const restored = await wasm.append(edited.data, {
            mutations: restore,
            modifiedAt: 'D:20261016000001Z',
            appearanceSource: new Blob([source]),
        });
        if ('status' in restored) {
            throw new Error(`Expected the original appearance to restore: ${JSON.stringify(restored)}`);
        }
        const restoredDocument = await PDFDocument.load(restored.data);
        const restoredAnnotation = restoredDocument.getPage(0).node.lookup(PDFName.of('Annots'), PDFArray).lookup(0, PDFDict);
        const restoredAppearance = restoredDocument.context.lookup(
            restoredAnnotation.lookup(PDFName.of('AP'), PDFDict).get(PDFName.of('N')),
        );
        const originalAppearance = original.context.lookup(appearance);
        if (!(restoredAppearance instanceof PDFRawStream) || !(originalAppearance instanceof PDFRawStream)) {
            throw new Error('Expected saved appearance streams');
        }
        expect(restoredAppearance.contents).toEqual(originalAppearance.contents);
        expect(restoredAnnotation.lookup(PDFName.of('Contents'), PDFString, PDFHexString).decodeText()).toBe('Original');
        const restoredFont = restoredAppearance.dict
            .lookup(PDFName.of('Resources'), PDFDict)
            .lookup(PDFName.of('Font'), PDFDict)
            .lookup(PDFName.of('F1'), PDFDict);
        expect(restoredFont.get(PDFName.of('BaseFont'))).toBe(PDFName.of('Times-Italic'));
    });

    it.each([false, true])(
        'publishes a complete bounded note save, or no bytes when a continuation fails: %s',
        async (failContinuation) => {
            const input = await createPdf({ pageWidths: [200] });
            const original = input.slice();
            const mutations = normalizePdfNativeMutationSet(
                {
                    freeTextNotes: Array.from({ length: 257 }, (_, index) => ({
                        stableKey: `new-browser-note-${index}`,
                        pageIndex: failContinuation && index === 256 ? 1 : 0,
                        text: `Note ${index}`,
                        markerRect: {
                            left: 0.1,
                            top: 0.1,
                            width: 0.1,
                            height: 0.1,
                        },
                    })),
                },
                'Browser continuation notes',
            );
            const wasm = await loadWasmRunner();
            const result = await wasm.append(input, {
                mutations,
                modifiedAt: 'D:20261013000000Z',
            });
            expect(input).toEqual(original);
            if (failContinuation) {
                expect(result).toMatchObject({ status: 'failed' });
                expect(result).not.toHaveProperty('data');
                return;
            }
            if ('status' in result) {
                throw new Error('Expected all note continuations to save');
            }
            expect(result.identityBindings.map((binding) => binding.annotationId).sort()).toEqual(
                mutations.freeTextNotes!.map((note) => note.stableKey).sort(),
            );
            const reopened = await PDFDocument.load(result.data);
            const annotations = reopened.getPage(0).node.lookup(PDFName.of('Annots'), PDFArray);
            const texts = Array.from({ length: annotations.size() }, (_, index) => annotations.lookup(index, PDFDict))
                .filter((annotation) => annotation.get(PDFName.of('Subtype')) === PDFName.of('Text'))
                .map((annotation) => annotation.lookup(PDFName.of('Contents'), PDFString, PDFHexString).decodeText());
            expect(texts.sort()).toEqual(mutations.freeTextNotes!.map((note) => note.text).sort());
        },
    );

    it('fails an append whose file reads its appended revision back short instead of hashing a zero-filled tail', async () => {
        const input = await createPdf({ pageWidths: [200] });
        await loadWasmRunner();
        const engine = await import('@app/platform/browser/pdfPageEngine');
        let buffer = input.slice();
        let length = input.byteLength;
        const base = input.byteLength;
        let revisionReads = 0;
        const file = {
            read(into: Uint8Array, at: number) {
                // The engine reads its revision back once as it writes it; the
                // read of the whole revision after that, for its digest, comes
                // back one byte short, as from a store file cut under it.
                const wholeRevision = at === base && at + into.byteLength === length;
                revisionReads += wholeRevision ? 1 : 0;
                const end = wholeRevision && revisionReads > 1 ? length - 1 : length;
                return engine.readBytesAt(buffer.subarray(0, end), into, at);
            },
            write(bytes: Uint8Array, at: number) {
                if (at + bytes.byteLength > buffer.byteLength) {
                    const grown = new Uint8Array(Math.max(at + bytes.byteLength, buffer.byteLength * 2));
                    grown.set(buffer.subarray(0, length));
                    buffer = grown;
                }
                buffer.set(bytes, at);
                length = Math.max(length, at + bytes.byteLength);
            },
        };

        await expect(
            engine.appendPdfMutations(file, base, {
                mutations: { pageRotations: [{ pageIndex: requirePageIndex(0), angle: 90 }] },
                modifiedAt: 'D:20261201000000Z',
            }),
        ).rejects.toThrow('The document ended before its cross-reference said');
        expect(revisionReads).toBe(2);
    });

    it('appends cleanly across multi-block prefixes, multi-chunk continuations, and rejects short prefix or continuation reads', async () => {
        const pdfDoc = await PDFDocument.create();
        const pageComment = `q Q\n%${'.'.repeat(2048)}\n`;
        for (let page = 0; page < 128; page += 1) {
            const added = pdfDoc.addPage([200, 100]);
            const streamRef = pdfDoc.context.register(pdfDoc.context.stream(pageComment));
            added.node.set(PDFName.of('Contents'), streamRef);
        }
        const input = await pdfDoc.save({ useObjectStreams: false });
        await loadWasmRunner();
        const engine = await import('@app/platform/browser/pdfPageEngine');
        const base = input.byteLength;
        expect(base).toBeGreaterThan(256 * 1024);

        const makeGrowableFile = (initial: Uint8Array) => {
            let buffer = initial.slice();
            let length = initial.byteLength;
            const file = {
                read(into: Uint8Array, at: number) {
                    return engine.readBytesAt(buffer.subarray(0, length), into, at);
                },
                write(bytes: Uint8Array, at: number) {
                    if (at + bytes.byteLength > buffer.byteLength) {
                        const grown = new Uint8Array(Math.max(at + bytes.byteLength, buffer.byteLength * 2));
                        grown.set(buffer.subarray(0, length));
                        buffer = grown;
                    }
                    buffer.set(bytes, at);
                    length = Math.max(length, at + bytes.byteLength);
                },
            };
            return {
                file,
                bytes: () => buffer.slice(0, length),
                truncate: (next: number) => {
                    length = next;
                },
            };
        };

        // Multi-block prefix append produces byte-identical output and exact digest under fixed trailer /ID entropy.
        const rotated = makeGrowableFile(input);
        const rotationRequest = {
            mutations: { pageRotations: [{ pageIndex: requirePageIndex(0), angle: 90 as const }] },
            modifiedAt: 'D:20261201000000Z',
        };
        const randomSpy = vi
            .spyOn(globalThis.crypto, 'getRandomValues')
            .mockImplementation(<T extends ArrayBufferView | null>(array: T): T => {
                if (array instanceof Uint8Array) {
                    array.fill(0x5a);
                }
                return array;
            });
        let first;
        let second;
        try {
            first = await engine.appendPdfMutations(rotated.file, base, rotationRequest);
            second = await engine.appendPdfMutationsToBytes(input, rotationRequest);
        } finally {
            randomSpy.mockRestore();
        }
        if ('status' in first || 'status' in second) {
            throw new Error('Expected multi-block rotation append to succeed');
        }
        expect(first.pageCount).toBe(128);
        expect(first.sha256).toBe(second.sha256);
        expect(rotated.bytes()).toEqual(second.data);
        const reopened = await PDFDocument.load(rotated.bytes());
        expect(reopened.getPageCount()).toBe(128);
        expect(reopened.getPage(0).getRotation().angle).toBe(90);

        // A backing file truncated below `base` is rejected with the short-read error.
        const truncatedPrefix = makeGrowableFile(input.subarray(0, base - 1));
        await expect(engine.appendPdfMutations(truncatedPrefix.file, base, rotationRequest)).rejects.toThrow(
            'The document ended before its cross-reference said',
        );

        // Multi-chunk continuation reads newly appended bytes past `base` live across chunks.
        const notes = normalizePdfNativeMutationSet(
            {
                freeTextNotes: Array.from({ length: 257 }, (_, index) => ({
                    stableKey: `multi-block-note-${index}`,
                    pageIndex: index % 128,
                    text: `Multi-block note ${index}`,
                    markerRect: { left: 0.1, top: 0.1, width: 0.1, height: 0.1 },
                })),
            },
            'Multi-block continuation notes',
        );
        const multiChunk = makeGrowableFile(input);
        const chunked = await engine.appendPdfMutations(multiChunk.file, base, {
            mutations: notes,
            modifiedAt: 'D:20261201000000Z',
        });
        if ('status' in chunked) {
            throw new Error(`Expected multi-chunk append to succeed: ${JSON.stringify(chunked)}`);
        }
        expect(chunked.identityBindings).toHaveLength(257);
        const chunkedDoc = await PDFDocument.load(multiChunk.bytes());
        expect(chunkedDoc.getPageCount()).toBe(128);

        // Truncating newly appended bytes between chunk 1 and chunk 2 must fail closed, never serving stale data.
        const failingMultiChunk = makeGrowableFile(input);
        let sawPostBaseWrite = false;
        let droppedAfterChunk1 = false;
        const cutBetweenChunks = {
            read(into: Uint8Array, at: number) {
                if (sawPostBaseWrite && !droppedAfterChunk1 && at >= base) {
                    droppedAfterChunk1 = true;
                    failingMultiChunk.truncate(base);
                }
                return failingMultiChunk.file.read(into, at);
            },
            write(bytes: Uint8Array, at: number) {
                if (at >= base) {
                    sawPostBaseWrite = true;
                }
                failingMultiChunk.file.write(bytes, at);
            },
        };
        await expect(
            engine.appendPdfMutations(cutBetweenChunks, base, {
                mutations: notes,
                modifiedAt: 'D:20261201000000Z',
            }),
        ).rejects.toThrow('The document ended before its cross-reference said');
    });

    it('inspects every page, or the requested ones, as desktop scan cleanup reads its page geometry', async () => {
        const wasm = await loadWasmRunner();
        const data = await createPdf({
            pageWidths: [200, 300],
            cropSecondPage: true,
            rotateSecondPage: true,
        });

        const inspected = await wasm.run('inspectScanCleanupPdf', {
            data,
            pages: [],
        });
        if (inspected === null || 'status' in inspected) {
            throw new Error('inspection failed');
        }
        expect(inspected.pageCount).toBe(2);
        const pages = inspected.pages.map((page) => decodePdfPageSizeRecord(page, inspected.pageCount, 'page'));
        expect(pages[0]).toMatchObject({
            pageNumber: 1,
            widthPoints: 200,
            heightPoints: 100,
            rotation: 0,
        });
        // The second page's view is its CropBox inside the MediaBox it keeps.
        expect(pages[1]).toMatchObject({
            pageNumber: 2,
            xPoints: 10,
            yPoints: 12,
            widthPoints: 270,
            heightPoints: 80,
            rotation: 90,
            mediaWidthPoints: 300,
            mediaHeightPoints: 120,
        });

        const selected = await wasm.run('inspectScanCleanupPdf', {
            data,
            pages: [2],
        });
        if (selected === null || 'status' in selected) {
            throw new Error('inspection failed');
        }
        expect(selected.pages.map((page) => decodePdfPageSizeRecord(page, selected.pageCount, 'page'))).toEqual([pages[1]]);
    });

    it("inspects past a form it cannot read, marking only that page's raster inventory incomplete", async () => {
        const wasm = await loadWasmRunner();
        const pdfDocument = await PDFDocument.create();
        const unreadable = pdfDocument.addPage([100, 100]);
        pdfDocument.addPage([100, 100]);
        // A form whose content declares an inline image of zero width, which
        // the content reader refuses to parse; pdfimages skips such a form.
        const form = pdfDocument.context.register(
            pdfDocument.context.stream('BI /W 0 /H 2 /BPC 8 /CS /G ID \x00\x00 EI', {
                Type: 'XObject',
                Subtype: 'Form',
                BBox: [0, 0, 1, 1],
            }),
        );
        unreadable.pushOperators(drawObject(unreadable.node.newXObject('F', form)));
        const data = await pdfDocument.save({ useObjectStreams: false });

        const inspected = await wasm.run('inspectScanCleanupPdf', {
            data,
            pages: [],
        });
        if (inspected === null || 'status' in inspected) {
            throw new Error('inspection failed');
        }
        expect(inspected.pages.map((page) => Reflect.get(page, 'rasterInventoryComplete'))).toEqual([false, true]);
    });

    it.each([
        [
            'rotation-90',
            {
                dpi: 72,
                renderBox: 'cropBox',
            },
        ],
        [
            'crop-region',
            {
                dpi: 72,
                renderBox: 'cropBox',
                preferNativeSamples: true,
                slice: {
                    x: 2,
                    y: 1,
                    width: 3,
                    height: 2,
                },
            },
        ],
        [
            'softmask-over-background',
            {
                dpi: 72,
                renderBox: 'cropBox',
                preferNativeSamples: true,
            },
        ],
        [
            'jpeg-gray',
            {
                dpi: 72,
                renderBox: 'cropBox',
            },
        ],
        [
            'jpeg-rgb',
            {
                dpi: 72,
                renderBox: 'cropBox',
            },
        ],
    ] as const)('rasterizes the %s scan page by range into the P6 PPM pdftoppm wrote for it', async (vector, request) => {
        const fixture = join(process.cwd(), 'native/scan-cleanup/tests/fixtures/source-raster', vector);
        const expected = new Uint8Array(await readFile(join(fixture, 'expected.ppm')));
        const wasm = await loadRangeWasmRunner();
        const source = rangeBlob(new Uint8Array(await readFile(join(fixture, 'input.pdf'))));

        const rendered = await wasm.run('renderScanCleanupRaster', {
            source,
            request: {
                pageNumber: 1,
                maxPixels: 1_000_000,
                ...request,
            },
        });

        if (isBrowserPageOpsWasmFailure(rendered)) {
            throw new Error(`raster failed: ${rendered.error.message}`);
        }
        expect(rendered.report).toEqual(renderedReportOf(expected));
        expect(rendered.data).toEqual(expected);
        expect(source.log.wholeReads).toBe(0);
    });

    it('preserves the full JPEG color scan across MCU rows and the partial bottom row', async () => {
        const pdf = await PDFDocument.create();
        const jpeg = await readFile(join(process.cwd(), 'native/evb-image-codecs/tests/fixtures/color-page-scan.jpg'));
        const image = await pdf.embedJpg(jpeg);
        pdf.addPage([image.width, image.height]).drawImage(image);
        const wasm = await loadRangeWasmRunner();
        const rendered = await wasm.run('renderScanCleanupRaster', {
            source: rangeBlob(await pdf.save()),
            request: { pageNumber: 1, dpi: 72, renderBox: 'cropBox', maxPixels: 736 * 1155, preferNativeSamples: true },
        });
        if (isBrowserPageOpsWasmFailure(rendered)) {
            throw new Error(rendered.error.message);
        }
        expect(rendered.report).toMatchObject({ status: 'rendered', compatibility: 'exact', width: 736, height: 1155 });
        // SHA-256 of the full P6 file from djpeg color-page-scan.jpg (libjpeg-turbo 3.2.1).
        expect(createHash('sha256').update(rendered.data).digest('hex')).toBe(
            '4f808e02d525816f1cdcfc5a93f5d6cd4265ad3c1db4920bc8906071b21775c5',
        );
    });

    it('keeps the decoded JPEG samples of a native-size scan, while OCR still declines the lossy source', async () => {
        const fixture = join(process.cwd(), 'native/scan-cleanup/tests/fixtures/source-raster/jpeg-rgb');
        const pdf = await PDFDocument.load(await readFile(join(fixture, 'input.pdf')));
        const page = pdf.getPage(0);
        page.setSize(8, 8);
        page.node.set(PDFName.of('Contents'), pdf.context.register(pdf.context.stream('q 8 0 0 8 0 0 cm /I0 Do Q')));
        const source = rangeBlob(await pdf.save());
        const wasm = await loadRangeWasmRunner();
        const request = { pageNumber: 1, dpi: 72, renderBox: 'cropBox', maxPixels: 64, preferNativeSamples: true } as const;
        const rendered = await wasm.run('renderScanCleanupRaster', { source, request });
        const expected = new Uint8Array(Buffer.concat([Buffer.from('P6\n8 8\n255\n'), await readFile(join(fixture, 'layer0.decoded'))]));
        expect(rendered).toEqual({ report: renderedReportOf(expected), data: expected });
        const ocr = await wasm.run('renderScanCleanupRaster', {
            source,
            request: { ...request, renderBox: 'viewport', nativeSamplesOnly: true },
        });
        expect(ocr).toMatchObject({ report: { status: 'unsupported' } });
        expect(source.log.wholeReads).toBe(0);
    });

    it('keeps the rounded viewport edge for OCR without changing the scan cleanup grid', async () => {
        const wasm = await loadRangeWasmRunner();
        const source = rangeBlob(new Uint8Array(await readFile(join(process.cwd(), 'tests/fixtures/electron/test-scanned.pdf'))));
        const render = (renderBox: 'viewport' | 'cropBox') =>
            wasm.run('renderScanCleanupRaster', {
                source,
                request: { pageNumber: 1, dpi: 150, renderBox, includeAnnotations: true, maxPixels: 3_000_000 },
            });

        // PDF.js first computes 150 / 72. Multiplying 792 by that scale gives 1650.0000000000002.
        const viewport = await render('viewport');
        if (isBrowserPageOpsWasmFailure(viewport)) {
            throw new Error(viewport.error.message);
        }
        expect(viewport.report).toMatchObject({ status: 'rendered', width: 1275, height: 1651 });
        expect(viewport.data.length).toBe('P6\n1275 1651\n255\n'.length + 1275 * 1651 * 3);
        const scan = await render('cropBox');
        if (isBrowserPageOpsWasmFailure(scan)) {
            throw new Error(scan.error.message);
        }
        expect(scan.report).toMatchObject({ status: 'rendered', width: 1275, height: 1650 });
        expect(source.log.wholeReads).toBe(0);
    });

    it('copies every native OCR sample and declines scaling, displaced images and annotations', async () => {
        const wasm = await loadRangeWasmRunner();
        const pdf = await PDFDocument.create();
        const page = pdf.addPage([4, 2]);
        const samples = Uint8Array.of(0, 255, 0, 127, 255, 1, 64, 192);
        page.node.setXObject(
            PDFName.of('Scan'),
            pdf.context.register(
                pdf.context.flateStream(samples, {
                    Type: 'XObject',
                    Subtype: 'Image',
                    Width: 4,
                    Height: 2,
                    ColorSpace: 'DeviceGray',
                    BitsPerComponent: 8,
                }),
            ),
        );
        const render = async (x: number, dpi = 72) => {
            page.node.set(
                PDFName.of('Contents'),
                pdf.context.register(pdf.context.stream(`q 0 0 4 2 re W n 4 0 0 2 ${x} 0 cm /Scan Do Q`)),
            );
            const source = rangeBlob(await pdf.save());
            const result = await wasm.run('renderScanCleanupRaster', {
                source,
                request: { pageNumber: 1, dpi, renderBox: 'viewport', includeAnnotations: true, nativeSamplesOnly: true, maxPixels: 32 },
            });
            expect(source.log.wholeReads).toBe(0);
            if (isBrowserPageOpsWasmFailure(result)) {
                throw new Error(result.error.message);
            }
            return result;
        };
        const expected = Uint8Array.from([...new TextEncoder().encode('P6\n4 2\n255\n'), ...Array.from(samples).flatMap((v) => [v, v, v])]);
        expect(await render(0)).toEqual({ report: renderedReportOf(expected), data: expected });
        expect((await render(0, 144)).report.status).toBe('unsupported');
        expect((await render(1)).report.status).toBe('unsupported');
        page.node.addAnnot(pdf.context.register(pdf.context.obj({ Type: 'Annot', Subtype: 'Square', Rect: [0, 0, 2, 1] })));
        expect((await render(0)).report.status).toBe('unsupported');
    });

    it('leaves embedded JPEG 2000 opacity to the general renderer without writing opaque rows', async () => {
        const fixture = join(process.cwd(), 'native/pdf-page-ops/tests/fixtures/scan-raster-jpx/rgb-alpha.pdf');
        const pdf = await PDFDocument.load(await readFile(fixture));
        for (const [, object] of pdf.context.enumerateIndirectObjects()) {
            if (object instanceof PDFRawStream && object.dict.get(PDFName.of('Subtype')) === PDFName.of('Image')) {
                object.dict.set(PDFName.of('SMaskInData'), PDFNumber.of(1));
            }
        }
        const wasm = await loadRangeWasmRunner();
        const result = await wasm.run('renderScanCleanupRaster', {
            source: rangeBlob(await pdf.save()),
            request: { pageNumber: 1, dpi: 96, renderBox: 'cropBox', maxPixels: 1_000_000 },
        });
        if (isBrowserPageOpsWasmFailure(result)) {
            throw new Error(result.error.message);
        }
        expect(result.report.status).toBe('unsupported');
        expect(result.data).toHaveLength(0);
    });

    // JPEG 2000 pages and the RGB bytes bundled Poppler 26.02.0 `pdftoppm
    // -cropbox -hide-annotations -r 96` wrote for them: lossy 9/7 gray and RGB
    // (with the color transform), 16-bit, 1-bit, signed, alpha and sYCC
    // components. The engine decodes JPX with OpenJPEG, as Poppler does.
    it.each(['gray', 'rgb', 'gray16', 'rgb16', 'gray1', 'gray-signed', 'gray-alpha', 'rgb-alpha', 'sycc444'] as const)(
        'rasterizes a %s JPEG 2000 scan page by range into the P6 PPM pdftoppm wrote for it',
        async (name) => {
            const fixture = join(process.cwd(), 'native/pdf-page-ops/tests/fixtures/scan-raster-jpx');
            const expected = new Uint8Array(await readFile(join(fixture, `${name}-expected.ppm`)));
            const wasm = await loadRangeWasmRunner();

            const rendered = await wasm.run('renderScanCleanupRaster', {
                source: rangeBlob(new Uint8Array(await readFile(join(fixture, `${name}.pdf`)))),
                request: {
                    pageNumber: 1,
                    dpi: 96,
                    renderBox: 'cropBox',
                    maxPixels: 1_000_000,
                },
            });

            if (isBrowserPageOpsWasmFailure(rendered)) {
                throw new Error(`raster failed: ${rendered.error.message}`);
            }
            expect(rendered.report).toEqual(renderedReportOf(expected));
            expect(rendered.data).toEqual(expected);
        },
    );

    it("keeps an RGB JPEG near when its PDF overrides the stream's color transform", async () => {
        const fixture = join(process.cwd(), 'native/scan-cleanup/tests/fixtures/source-raster/jpeg-rgb');
        const pdfDocument = await PDFDocument.load(await readFile(join(fixture, 'input.pdf')));
        for (const [, object] of pdfDocument.context.enumerateIndirectObjects()) {
            if (object instanceof PDFRawStream && object.dict.get(PDFName.of('Subtype')) === PDFName.of('Image')) {
                object.dict.set(PDFName.of('DecodeParms'), pdfDocument.context.obj({ ColorTransform: 1 }));
            }
        }
        const wasm = await loadRangeWasmRunner();

        const rendered = await wasm.run('renderScanCleanupRaster', {
            source: rangeBlob(new Uint8Array(await pdfDocument.save())),
            request: {
                pageNumber: 1,
                dpi: 72,
                renderBox: 'cropBox',
                maxPixels: 1_000_000,
            },
        });

        if (isBrowserPageOpsWasmFailure(rendered)) {
            throw new Error(`raster failed: ${rendered.error.message}`);
        }
        expect(rendered.report).toMatchObject({ status: 'rendered', compatibility: 'near' });
    });

    it('reports a corrupt JPEG as a decode failure and paints the next page exactly', async () => {
        const fixture = join(process.cwd(), 'native/scan-cleanup/tests/fixtures/source-raster/jpeg-gray');
        const valid = new Uint8Array(await readFile(join(fixture, 'input.pdf')));
        // The same page with its JPEG's start-of-image marker broken.
        const broken = valid.slice();
        const start = Buffer.from(broken).indexOf(Buffer.from([0xff, 0xd8, 0xff]));
        expect(start).toBeGreaterThan(0);
        broken[start + 1] = 0x00;
        const wasm = await loadRangeWasmRunner();
        const request = {
            pageNumber: 1,
            dpi: 72,
            renderBox: 'cropBox',
            maxPixels: 1_000_000,
        } as const;

        const failed = await wasm.run('renderScanCleanupRaster', {
            source: rangeBlob(broken),
            request,
        });
        const rendered = await wasm.run('renderScanCleanupRaster', {
            source: rangeBlob(valid),
            request,
        });

        // A malformed stream is a decode error. A WASM trap would surface as too-large.
        expect(failed).toMatchObject({
            status: 'failed',
            error: { code: 'native-failure', message: expect.stringContaining('JPEG image is not decodable') },
        });
        const expected = new Uint8Array(await readFile(join(fixture, 'expected.ppm')));
        expect(rendered).toEqual({ report: renderedReportOf(expected), data: expected });
    });

    it('reports a page with vector content unsupported, for PDF.js to paint', async () => {
        const pdfDocument = await PDFDocument.create();
        pdfDocument.addPage([200, 100]).drawRectangle({
            x: 10,
            y: 10,
            width: 50,
            height: 20,
        });
        const wasm = await loadRangeWasmRunner();
        const rendered = await wasm.run('renderScanCleanupRaster', {
            source: rangeBlob(new Uint8Array(await pdfDocument.save())),
            request: {
                pageNumber: 1,
                dpi: 72,
                renderBox: 'cropBox',
                maxPixels: 1_000_000,
            },
        });

        if (isBrowserPageOpsWasmFailure(rendered)) {
            throw new Error(`raster failed: ${rendered.error.message}`);
        }
        expect(rendered.report).toEqual({ status: 'unsupported', unsupported: expect.any(String), reason: expect.any(String) });
        expect(rendered.data.byteLength).toBe(0);
    });

    it('decrypts an encrypted PDF through Blob-backed OP_DECRYPT_FILE with the correct password and opens plaintext without rewriting', async () => {
        const encryptedPdf = await readPasswordProtectedPdf();
        const wasm = await loadWasmRunner();

        const result = await wasm.run('decrypt', {
            source: new Blob([encryptedPdf]),
            password: 'frame-secret',
        });

        expect(result).toMatchObject({
            format: 'evb-pdf-decrypt',
            schemaVersion: 1,
            outcome: 'rewritten',
            wasEncrypted: true,
        });
        if (!('outcome' in result) || result.outcome !== 'rewritten') {
            throw new Error('Expected rewritten decrypt outcome');
        }
        expect(result.data).not.toEqual(encryptedPdf);
        const opened = await PDFDocument.load(result.data);
        expect(opened.getPageCount()).toBe(1);

        // Plaintext PDF with literal `/Encrypt` comment bytes reports `opened` without rewriting.
        const commentParts = [
            '%PDF-1.7\n',
            '1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n',
            '2 0 obj\n<< /Type /Pages /Count 1 /Kids [3 0 R] >>\nendobj\n',
            '3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] /Contents 4 0 R >>\nendobj\n',
            '4 0 obj\n<< /Length 12 >>\nstream\n% /Encrypt\n\nendstream\nendobj\n',
        ];
        const offsets: number[] = [];
        let cursor = commentParts[0]!.length;
        for (let i = 1; i < commentParts.length; i += 1) {
            offsets.push(cursor);
            cursor += commentParts[i]!.length;
        }
        const commentPdf = new TextEncoder().encode(
            `${commentParts.join('')}xref\n0 5\n0000000000 65535 f \n${offsets.map((off) => `${String(off).padStart(10, '0')} 00000 n \n`).join('')}trailer\n<< /Size 5 /Root 1 0 R >>\nstartxref\n${cursor}\n%%EOF\n`,
        );
        const plainResult = await wasm.run('decrypt', {
            source: new Blob([commentPdf]),
            password: '',
        });
        expect(plainResult).toEqual({
            format: 'evb-pdf-decrypt',
            schemaVersion: 1,
            outcome: 'opened',
            wasEncrypted: false,
            revision: null,
        });
        expect(wasm.fetchMock).toHaveBeenCalledOnce();
    });

    it('reports a typed password failure through Blob-backed OP_DECRYPT_FILE', async () => {
        const encryptedPdf = await readPasswordProtectedPdf();
        const wasm = await loadWasmRunner();

        const result = await wasm.run('decrypt', {
            source: new Blob([encryptedPdf]),
            password: 'wrong-password',
        });

        expect(result).toMatchObject({
            status: 'failed',
            error: { code: 'needs-password' },
        });
    });

    it('parses reachable FreeText and Popup entries through the writer WASM operation', async () => {
        const data = new Uint8Array(await readFile(join(process.cwd(), 'tests/fixtures/electron/freetext-lifecycle-test.pdf')));
        const wasm = await loadWasmRunner();
        const result = await wasm.run('parseAnnotations', { source: new Blob([data]) });
        expect(result).not.toBeNull();
        if (result === null || 'status' in result) {
            throw new Error('Expected annotation parse WASM output');
        }

        const parsed = decodeBrowserPdfAnnotationsOutput(result.data);
        expect(parsed.pageCount).toBe(1);
        expect(parsed.entities.map((entity) => entity.kind)).toEqual(['note', 'text-box', 'text-box']);
        expect(parsed.entities.map((entity) => entity.name)).toEqual([
            'lifecycle-note',
            'lifecycle-text-box-one',
            'lifecycle-text-box-two',
        ]);
        expect(parsed.foreign).toEqual([]);
    });

    it('decodes annotation parse output of any total size and keeps the desktop entry limit', async () => {
        const data = new Uint8Array(await readFile(join(process.cwd(), 'tests/fixtures/electron/freetext-lifecycle-test.pdf')));
        const wasm = await loadWasmRunner();
        const result = await wasm.run('parseAnnotations', { source: new Blob([data]) });
        if (result === null || 'status' in result) {
            throw new Error('Expected annotation parse WASM output');
        }
        const [header, firstChunk] = new TextDecoder().decode(result.data).split('\n');
        const note = (JSON.parse(firstChunk!) as { entries: Array<Record<string, unknown>> }).entries[0]!;
        const output = (entryCount: number, entriesPerLine: number, entry: unknown = note) => {
            const lines = [header!];
            for (let offset = 0; offset < entryCount; offset += entriesPerLine) {
                lines.push(
                    JSON.stringify({
                        chunkIndex: lines.length - 1,
                        entries: new Array(Math.min(entriesPerLine, entryCount - offset)).fill(entry),
                    }),
                );
            }
            return new TextEncoder().encode(`${lines.join('\r\n')}\n`);
        };

        // Desktop reads its parse session without a total byte limit.
        const longNote = {
            ...note,
            contents: 'Long note text. '.repeat(500),
        };
        const large = output(2_500, 400, longNote);
        expect(large.byteLength).toBeGreaterThan(16 * 1024 * 1024);
        const parsed = decodeBrowserPdfAnnotationsOutput(large);
        expect(parsed.entities).toHaveLength(2_500);
        expect(parsed.entities.at(-1)).toEqual(longNote);

        expect(() => decodeBrowserPdfAnnotationsOutput(output(PDF_ANNOTATION_PARSE_MAX_ENTRIES + 1, 2_000))).toThrow(
            `contains more than ${PDF_ANNOTATION_PARSE_MAX_ENTRIES} entries`,
        );
        const longLine = new TextEncoder().encode(
            `${header}\n${JSON.stringify({
                chunkIndex: 0,
                entries: [],
                padding: 'x'.repeat(PDF_ANNOTATION_PARSE_MAX_LINE_BYTES),
            })}\n`,
        );
        expect(decodeBrowserPdfAnnotationsOutput(output(1, 1)).entities).toEqual([note]);
        expect(() => decodeBrowserPdfAnnotationsOutput(longLine)).toThrow('line 2 exceeds');
        expect(() => decodeBrowserPdfAnnotationsOutput(Uint8Array.of(...new TextEncoder().encode(`${header}\n`), 0xff, 0x0a))).toThrow(
            'not valid UTF-8',
        );
    });

    it('matches pdf-lib page summaries for representative operations', async () => {
        const basePdf = await createPdf({
            pageWidths: [200, 300, 400],
            cropSecondPage: true,
            rotateSecondPage: true,
        });
        const insertionPdf = await createPdf({ pageWidths: [500] });

        const wasm = await loadWasmRunner();
        const wasmDelete = await wasm.structure({ kind: 'delete', pages: [2] }, [basePdf]);
        const wasmExtract = await wasm.structure({ kind: 'extract', pages: [3, 1] }, [basePdf]);
        const wasmReorder = await wasm.structure({ kind: 'reorder', pages: [3, 1, 2] }, [basePdf]);
        const wasmInsert = await wasm.structure({ kind: 'insert', afterPage: 1 }, [basePdf, insertionPdf]);
        const wasmRotate = await wasm.append(basePdf, {
            mutations: {
                pageRotations: [
                    {
                        pageIndex: requirePageIndex(0),
                        angle: 90,
                    },
                    {
                        pageIndex: requirePageIndex(2),
                        angle: 90,
                    },
                ],
            },
            modifiedAt: 'D:20261012000000Z',
        });
        const wasmCrop = await wasm.append(basePdf, {
            mutations: {
                pageCrops: [
                    {
                        pageIndex: requirePageIndex(0),
                        top: 4,
                        bottom: 6,
                        left: 8,
                        right: 10,
                    },
                ],
            },
            modifiedAt: 'D:20261012000000Z',
        });
        const wasmRemoveCrop = await wasm.append(basePdf, {
            mutations: { pageCropRemovals: [requirePageIndex(1)] },
            modifiedAt: 'D:20261012000000Z',
        });
        const wasmGeometry = await wasm.run('getPageGeometry', {
            source: new Blob([basePdf]),
            pageNumber: 2,
        });

        expect(wasmDelete).not.toBeNull();
        expect(wasmExtract).not.toBeNull();
        expect(wasmReorder).not.toBeNull();
        expect(wasmInsert).not.toBeNull();
        expect(wasmRotate).not.toBeNull();
        expect(wasmCrop).not.toBeNull();
        expect(wasmRemoveCrop).not.toBeNull();
        expect(wasmGeometry).not.toBeNull();
        assertSuccessfulWasmMutation(wasmDelete);
        assertSuccessfulWasmMutation(wasmExtract);
        assertSuccessfulWasmMutation(wasmReorder);
        assertSuccessfulWasmMutation(wasmInsert);
        assertSuccessfulWasmMutation(wasmRotate);
        assertSuccessfulWasmMutation(wasmCrop);
        assertSuccessfulWasmMutation(wasmRemoveCrop);
        expect(wasm.fetchMock).toHaveBeenCalledWith(`https://viewer.test${browserWasmPath('evb-pdf-page-ops.wasm')}`, {
            signal: expect.any(AbortSignal),
        });

        expect((await summarizePdf(wasmDelete.data)).map((page) => page.mediaBox.width)).toEqual([200, 400]);
        expect((await summarizePdf(wasmExtract.data)).map((page) => page.mediaBox.width)).toEqual([400, 200]);
        expect((await summarizePdf(wasmReorder.data)).map((page) => page.mediaBox.width)).toEqual([400, 200, 300]);
        expect((await summarizePdf(wasmInsert.data)).map((page) => page.mediaBox.width)).toEqual([200, 500, 300, 400]);
        expect((await summarizePdf(wasmRotate.data)).map((page) => page.rotation)).toEqual([90, 90, 90]);
        expect((await summarizePdf(wasmCrop.data))[0]?.cropBox).toEqual({
            x: 8,
            y: 6,
            width: 182,
            height: 90,
        });
        expect((await summarizePdf(wasmRemoveCrop.data))[1]?.cropBox).toBeNull();
        expect(wasmGeometry).toEqual({
            userUnit: 1,
            mediaBox: {
                x: 0,
                y: 0,
                width: 300,
                height: 120,
            },
            cropBox: {
                x: 10,
                y: 12,
                width: 270,
                height: 80,
            },
            rotation: 90,
        });
    });

    it('saves one physical inch on mixed UserUnit pages and retains their scale', async () => {
        const pdf = await PDFDocument.create();
        for (const userUnit of [1, 2]) {
            const page = pdf.addPage([300, 200]);
            page.node.set(PDFName.of('UserUnit'), PDFNumber.of(userUnit));
        }
        const data = new Uint8Array(await pdf.save());
        const wasm = await loadWasmRunner();
        const result = await wasm.append(data, {
            mutations: {
                pageCrops: [
                    {
                        pageIndex: requirePageIndex(0),
                        top: 0,
                        bottom: 0,
                        left: 72,
                        right: 0,
                        physical: true,
                    },
                    {
                        pageIndex: requirePageIndex(1),
                        top: 0,
                        bottom: 0,
                        left: 72,
                        right: 0,
                        physical: true,
                    },
                ],
            },
            modifiedAt: 'D:20261012000000Z',
        });
        assertSuccessfulWasmMutation(result);
        const reopened = await PDFDocument.load(result.data);
        for (const [index, page] of reopened.getPages().entries()) {
            const userUnit = page.node.lookup(PDFName.of('UserUnit'), PDFNumber).asNumber();
            expect(userUnit).toBe(index + 1);
            expect(page.getCropBox().x).toBe(72 / userUnit);
            expect((page.getCropBox().x * userUnit) / 72).toBe(1);
        }
        expect(
            await wasm.run('getPageGeometry', {
                source: new Blob([result.data.slice()]),
                pageNumber: 2,
            }),
        ).toMatchObject({
            userUnit: 2,
            cropBox: reopened.getPage(1).getCropBox(),
        });
        const raw = await wasm.append(data, {
            mutations: {
                pageCrops: [
                    {
                        pageIndex: requirePageIndex(1),
                        top: 0,
                        bottom: 0,
                        left: 72,
                        right: 0,
                    },
                ],
            },
            modifiedAt: 'D:20261012000000Z',
        });
        assertSuccessfulWasmMutation(raw);
        expect((await PDFDocument.load(raw.data)).getPage(1).getCropBox().x).toBe(72);
    });

    it('preserves outlines and remaps page labels across browser page operations', async () => {
        const basePdf = await createMetadataPdf();
        const insertionPdf = await createPdf({ pageWidths: [500] });
        const wasm = await loadWasmRunner();
        const operations = [
            {
                result: await wasm.structure({ kind: 'delete', pages: [2] }, [basePdf]),
                labels: ['1', 'II'],
                destinationPage: 2,
            },
            {
                result: await wasm.structure({ kind: 'reorder', pages: [3, 1, 2] }, [basePdf]),
                labels: ['II', '1', 'I'],
                destinationPage: 1,
            },
            {
                result: await wasm.structure({ kind: 'insert', afterPage: 1 }, [basePdf, insertionPdf]),
                // The unlabelled inserted page continues the range it lands in.
                labels: ['1', '2', 'I', 'II'],
                destinationPage: 4,
            },
        ];

        for (const operation of operations) {
            assertSuccessfulWasmMutation(operation.result);
            const output = await PDFDocument.load(operation.result.data);
            expect(output.catalog.get(PDFName.of('Outlines'))).toBeDefined();
            expect((await readPdfCatalogWithPdfjs(operation.result.data)).pageLabels).toEqual(operation.labels);
            expect(readOutlineDestination(output).objectNumber).toBe(output.getPage(operation.destinationPage - 1).ref.objectNumber);
        }
    });

    it('reads catalog and conformance and merges N documents through EPPO v3', async () => {
        const sourcePdf = await createMetadataPdf();
        const sourceSnapshot = sourcePdf.slice();
        const secondPdf = await createPdf({ pageWidths: [500] });
        const wasm = await loadWasmRunner();

        const catalogResult = await wasm.run('readCatalog', { source: new Blob([sourcePdf]) });
        expect(catalogResult).toEqual({
            bookmarks: [
                {
                    title: 'Page three',
                    pageIndex: 2,
                    pageYRatio: 0,
                    originalDestination: {
                        kind: 'Fit',
                        coordinates: [],
                        sourceTarget: 2,
                    },
                    namedDest: null,
                    bold: false,
                    italic: false,
                    color: null,
                    items: [],
                },
            ],
            openingPageIndex: null,
            pageLabels: [
                {
                    pageIndex: 0,
                    style: 'D',
                    start: 1,
                },
                {
                    pageIndex: 1,
                    style: 'R',
                    start: 1,
                },
            ],
        });

        const conformanceResult = await wasm.run('conformance', { source: new Blob([sourcePdf]) });
        expect(conformanceResult).toEqual({
            isSigned: false,
            isEncrypted: false,
            isTagged: false,
            hasAcroForm: false,
            hasXfa: false,
            hasAcroFormFields: false,
            needsRendering: false,
            pdfaLevel: null,
            pdfaMetadataReason: 'absent',
        });

        const xfaPdf = await PDFDocument.load(sourcePdf);
        xfaPdf.catalog.set(PDFName.of('NeedsRendering'), xfaPdf.context.register(xfaPdf.context.obj(true)));
        xfaPdf.catalog.set(PDFName.of('AcroForm'), xfaPdf.context.obj({ Fields: [], XFA: PDFString.of('<xdp/>') }));
        expect(await wasm.run('conformance', { source: new Blob([new Uint8Array(await xfaPdf.save())]) })).toMatchObject({
            hasAcroForm: true,
            hasXfa: true,
            hasAcroFormFields: false,
            needsRendering: true,
        });

        const field = xfaPdf.context.register(xfaPdf.context.obj({ FT: 'Tx', T: PDFString.of('Customer') }));
        xfaPdf.catalog.delete(PDFName.of('NeedsRendering'));
        xfaPdf.catalog.set(PDFName.of('AcroForm'), xfaPdf.context.obj({ Fields: [field], XFA: PDFString.of('<xdp/>') }));
        expect(await wasm.run('conformance', { source: new Blob([new Uint8Array(await xfaPdf.save())]) })).toMatchObject({
            hasAcroForm: true,
            hasXfa: true,
            hasAcroFormFields: true,
            needsRendering: false,
        });

        const mergedResult = await wasm.structure({ kind: 'merge' }, [sourcePdf, secondPdf]);
        assertSuccessfulWasmMutation(mergedResult);
        expect(mergedResult.pageCount).toBe(4);
        const merged = await PDFDocument.load(mergedResult.data);
        const mergedCatalog = await wasm.run('readCatalog', { source: new Blob([mergedResult.data]) });
        expect(mergedCatalog).toMatchObject({
            bookmarks: [
                {
                    title: 'Page three',
                    pageIndex: 2,
                    originalDestination: {
                        kind: 'Fit',
                        coordinates: [],
                        sourceTarget: 2,
                    },
                },
            ],
            pageLabels: [
                {
                    pageIndex: 0,
                    style: 'D',
                },
                {
                    pageIndex: 1,
                    style: 'R',
                },
                { pageIndex: 3 },
            ],
        });
        expect(readOutlineDestination(merged).objectNumber).toBe(merged.getPage(2).ref.objectNumber);
        expect(sourcePdf).toEqual(sourceSnapshot);
    });

    it('review-b6yr reads valid sibling bookmarks when one destination is dangling', async () => {
        const data = await createOutlinePdf((_pdfDocument, pages) => [
            {
                Title: PDFString.of('Valid first'),
                Dest: [pages[0], PDFName.of('Fit')],
            },
            {
                Title: PDFString.of('Target under review'),
                Dest: PDFRef.of(9999),
            },
            {
                Title: PDFString.of('Valid last'),
                Dest: [pages[2], PDFName.of('FitH'), null],
            },
        ]);
        const wasm = await loadWasmRunner();
        const catalog = await wasm.run('readCatalog', { source: new Blob([data.slice()]) });
        if (catalog === null || 'status' in catalog) {
            throw new Error('Expected a successful browser page-ops catalog read');
        }

        expect(catalog.bookmarksError).toBeUndefined();
        expect(catalog.bookmarks?.map((bookmark) => [bookmark.title, bookmark.pageIndex])).toEqual([
            ['Valid first', 0],
            ['Target under review', null],
            ['Valid last', 2],
        ]);
    });

    it('review-b6yr keeps an untouched Unicode named destination when another bookmark is renamed', async () => {
        const data = await createOutlinePdf((pdfDocument, pages) => {
            pdfDocument.catalog.set(
                PDFName.of('Names'),
                pdfDocument.context.obj({ Dests: { Names: [PDFHexString.fromText('caf\u00e9'), [pages[2], PDFName.of('FitH'), null]] } }),
            );
            return [
                {
                    Title: PDFString.of('Chapter'),
                    Dest: [pages[1], PDFName.of('Fit')],
                },
                {
                    Title: PDFString.of('Named'),
                    Dest: PDFHexString.fromText('caf\u00e9'),
                },
            ];
        });
        const source = await readOutlineTargets(data);

        const saved = await readOutlineTargets(await renameFirstBookmarkAndSave(data));

        expect(saved.map((target) => target.title)).toEqual(['Chapter renamed', 'Named']);
        expect(saved[1]).toEqual(source[1]);
    });

    it.each([
        ['a PDFDocEncoding name', 'caf\u00e9', PDFHexString.of('636166E9')],
        ['an ASCII name stored as UTF-16', 'chapter', PDFHexString.fromText('chapter')],
        ['a name with surrounding spaces', ' intro ', PDFString.of(' intro ')],
    ])('keeps the name tree bytes of an untouched named destination in %s when another bookmark is renamed', async (_case, name, key) => {
        const data = await createOutlinePdf((pdfDocument, pages) => {
            pdfDocument.catalog.set(
                PDFName.of('Names'),
                pdfDocument.context.obj({ Dests: { Names: [key, [pages[2], PDFName.of('FitH'), null]] } }),
            );
            return [
                {
                    Title: PDFString.of('Chapter'),
                    Dest: [pages[1], PDFName.of('Fit')],
                },
                {
                    Title: PDFString.of('Named'),
                    Dest: key,
                },
            ];
        });

        const saved = await renameFirstBookmarkAndSave(data);

        const savedDocument = await PDFDocument.load(saved);
        const treeKey = savedDocument.catalog
            .lookup(PDFName.of('Names'), PDFDict)
            .lookup(PDFName.of('Dests'), PDFDict)
            .lookup(PDFName.of('Names'), PDFArray)
            .get(0)
            .toString();
        expect(treeKey).toBe(key.toString());
        expect((await readOutlineTargets(saved))[1]!.dest).toBe(treeKey);
        const reread = await (await loadWasmRunner()).run('readCatalog', { source: new Blob([saved]) });
        if (reread === null || 'status' in reread) {
            throw new Error('Expected a successful browser page-ops catalog read');
        }
        expect(reread.bookmarks?.[1]).toMatchObject({
            namedDest: name,
            pageIndex: 2,
        });
    });

    it('review-b6yr keeps an untouched GoToR with an indirect file specification when another bookmark is renamed', async () => {
        const data = await createOutlinePdf((pdfDocument, pages) => [
            {
                Title: PDFString.of('Chapter'),
                Dest: [pages[1], PDFName.of('Fit')],
            },
            {
                Title: PDFString.of('Remote'),
                A: {
                    S: PDFName.of('GoToR'),
                    F: pdfDocument.context.register(
                        pdfDocument.context.obj({
                            Type: PDFName.of('Filespec'),
                            F: PDFString.of('chapter-two.pdf'),
                            UF: PDFHexString.fromText('chapter-two.pdf'),
                        }),
                    ),
                    D: [0, PDFName.of('Fit')],
                },
            },
        ]);
        const source = await readOutlineTargets(data);

        const saved = await readOutlineTargets(await renameFirstBookmarkAndSave(data));

        expect(source[1]!.action?.file).toContain('/Filespec');
        expect(saved[1]).toEqual(source[1]);
    });

    it('lays out the selected pages on A4 print sheets through WASM operation 15', async () => {
        const basePdf = await createPdf({
            pageWidths: [200, 300, 400],
            rotateSecondPage: true,
        });
        const core = await loadCoreWithWasm();

        const single = await core.layoutPdfForPrint(basePdf, {
            pageNumbers: [3, 2],
            viewMode: 'single',
            orientation: 'auto',
        });
        // Sheets follow page order: page 2 (300x120 turned a quarter) prints
        // portrait and page 3 (400x140) landscape.
        expect(
            (await summarizePdf(single.data)).map((page) => [Math.round(page.mediaBox.width), Math.round(page.mediaBox.height)]),
        ).toEqual([
            [595, 842],
            [842, 595],
        ]);

        const facing = await core.layoutPdfForPrint(basePdf, {
            viewMode: 'facing-first-single',
            orientation: 'auto',
        });
        expect(facing.pageCount).toBe(2);
        expect(facing.report).toEqual({
            omittedAnnotationCount: 0,
            warnings: [],
        });

        // An unsupported printable Choice widget without /AP emits a typed omission warning
        // across the browser WASM RESPONSE_REPORTED_PDF contract without aborting layout.
        const widgetDoc = await PDFDocument.create();
        const widgetPage = widgetDoc.addPage([240, 180]);
        const choiceWidgetRef = widgetDoc.context.register(
            widgetDoc.context.obj({
                Type: 'Annot',
                Subtype: 'Widget',
                FT: 'Ch',
                T: PDFString.of('combo'),
                Rect: [20, 20, 120, 40],
                F: 4,
            }),
        );
        widgetPage.node.set(PDFName.of('Annots'), widgetDoc.context.obj([choiceWidgetRef]));
        const warned = await core.layoutPdfForPrint(await widgetDoc.save(), {
            viewMode: 'single',
            orientation: 'landscape',
        });
        expect(warned.pageCount).toBe(1);
        expect(warned.report).toEqual({
            omittedAnnotationCount: 1,
            warnings: [
                {
                    code: 'annotation-appearance-omitted',
                    pageNumber: 1,
                    annotationIndex: 1,
                    reason: 'unsupported-widget',
                },
            ],
        });
    });

    it('splits a scan and overlays its source text through the scan-cleanup writers', async () => {
        const source = await PDFDocument.create();
        const font = await source.embedFont(StandardFonts.Helvetica);
        for (const label of ['Left', 'Whole']) {
            source.addPage([200, 120]).drawText(`${label} source text`, {
                x: 10,
                y: 60,
                size: 10,
                font,
            });
        }
        const sourceData = new Uint8Array(await source.save());
        const core = await loadCoreWithWasm();

        const split = await core.splitPdfPages(sourceData, {
            catalog: 'assembly',
            pages: [
                {
                    sourcePageIndex: 0,
                    rotationQuarterTurns: 0,
                    outputs: [
                        {
                            cropRect: {
                                x: 0,
                                y: 0,
                                width: 100,
                                height: 120,
                            },
                        },
                        {
                            cropRect: {
                                x: 100,
                                y: 0,
                                width: 100,
                                height: 120,
                            },
                        },
                    ],
                },
                {
                    sourcePageIndex: 1,
                    rotationQuarterTurns: 0,
                    outputs: [
                        {
                            cropRect: {
                                x: 0,
                                y: 0,
                                width: 200,
                                height: 120,
                            },
                        },
                    ],
                },
            ],
        });
        expect(split.pageCount).toBe(3);
        expect(split.report).toEqual({ textOmittedSourcePages: [] });
        expect((await summarizePdf(split.data)).map((page) => Math.round((page.cropBox ?? page.mediaBox).width))).toEqual([100, 100, 200]);

        // Cleaned output pages carry no text until the overlay copies it.
        const staged = await PDFDocument.create();
        for (const width of [100, 100, 200]) {
            staged.addPage([width, 120]);
        }
        const identity: [number, number, number, number, number, number] = [1, 0, 0, 1, 0, 0];
        const overlaid = await core.overlayPdfTextLayers(new Uint8Array(await staged.save()), sourceData, {
            provenanceStampHex: '54455354',
            pages: [
                {
                    sourcePageIndex: 0,
                    outputPageIndex: 0,
                    matrix: identity,
                },
                {
                    sourcePageIndex: 1,
                    outputPageIndex: 2,
                    matrix: identity,
                },
            ],
        });
        expect(overlaid.pageCount).toBe(3);
        expect(overlaid.report).toEqual({ textOmittedSourcePages: [] });
        const output = await PDFDocument.load(overlaid.data);
        const info = output.context.lookup(output.context.trailerInfo.Info, PDFDict);
        expect(info.lookup(PDFName.of('EVBScanCleanup'), PDFString).decodeText()).toBe('54455354');
        const pageText = (index: number) => {
            const contents = output.getPage(index).node.Contents();
            if (contents === undefined) {
                return '';
            }
            const streams = contents instanceof PDFArray ? contents.asArray().map((ref) => output.context.lookup(ref)) : [contents];
            return streams
                .map((stream) => {
                    if (!(stream instanceof PDFRawStream)) {
                        throw new Error('Expected an encoded content stream');
                    }
                    return new TextDecoder().decode(decodePDFRawStream(stream).decode());
                })
                .join('\n');
        };
        expect(pageText(0)).toMatch(/T[jJ]/);
        expect(pageText(1)).not.toMatch(/T[jJ]/);
        expect(pageText(2)).toMatch(/T[jJ]/);
    });

    it('recompresses page images and returns only the revision to append', async () => {
        const jpeg = await readFile(join(process.cwd(), 'tests/fixtures/electron/early-print/breviary-1677-rubrics.jpg'));
        const document = await PDFDocument.create();
        const image = await document.embedJpg(jpeg);
        document.addPage([200, 218]).drawImage(image, {
            x: 0,
            y: 0,
            width: 200,
            height: 218,
        });
        const data = new Uint8Array(await document.save());
        const recompress = async (instructions: unknown) =>
            requireAppended(await runAppendedRevision('recompressImagesFile', data, instructions)) as {
                pageCount: number;
                length: number;
                data: Uint8Array;
                report: {
                    pages: number[];
                    images: Array<{ outcome: string; objectNumber: number; sourceBytes: number; recompressedBytes: number }>;
                };
            };

        const kept = await recompress({
            targetDpi: 72,
            quality: 60,
            maxByteRatio: 0.0001,
        });
        expect(kept.length).toBe(0);
        expect(kept.data.byteLength).toBe(0);
        expect(kept.report.pages).toEqual([]);
        expect(kept.report.images.map((entry) => entry.outcome)).toEqual(['not-smaller']);

        const recompressed = await recompress({
            targetDpi: 72,
            quality: 60,
            maxByteRatio: 0.9,
        });
        expect(recompressed.length).toBe(recompressed.data.byteLength);
        expect(recompressed.pageCount).toBe(1);
        expect(recompressed.report.pages).toEqual([1]);
        const [entry] = recompressed.report.images;
        expect(entry?.outcome).toBe('recompressed');
        expect(entry!.recompressedBytes).toBeLessThan(entry!.sourceBytes);
        const saved = new Uint8Array(data.byteLength + recompressed.data.byteLength);
        saved.set(data);
        saved.set(recompressed.data, data.byteLength);
        const reopened = await PDFDocument.load(saved);
        const stored = reopened.context.lookup(PDFRef.of(entry!.objectNumber));
        if (!(stored instanceof PDFRawStream)) {
            throw new Error('Expected the recompressed image stream');
        }
        expect(stored.getContentsSize()).toBe(entry!.recompressedBytes);
    });

    it.each([
        ['tagged-content', '/Figure <</MCID 0>> BDC'],
        ['optional-content', '/OC /Hidden BDC'],
    ])('decodes a %s image-replacement refusal with an empty browser revision', async (outcome, prefix) => {
        const source = await PDFDocument.create();
        const jpeg = await readFile(join(process.cwd(), 'tests/fixtures/electron/early-print/breviary-1677-rubrics.jpg'));
        const page = source.addPage([200, 218]);
        const image = await source.embedJpg(jpeg);
        page.node.set(
            PDFName.of('Contents'),
            source.context.register(source.context.stream(`${prefix}\nq 200 0 0 218 0 0 cm /Scan Do Q\nEMC\n`)),
        );
        const layer = source.context.register(
            source.context.obj({
                Type: 'OCG',
                Name: PDFString.of('Hidden'),
            }),
        );
        page.node.set(
            PDFName.of('Resources'),
            source.context.obj({
                XObject: { Scan: image.ref },
                Properties: { Hidden: layer },
            }),
        );
        source.catalog.set(
            PDFName.of('OCProperties'),
            source.context.obj({
                OCGs: [layer],
                D: { OFF: [layer] },
            }),
        );
        const data = new Uint8Array(await source.save());
        const replacement = await PDFDocument.create();
        replacement.addPage([200, 218]);
        const result = requireAppended(
            await runAppendedRevision(
                'replacePageImagesFile',
                data,
                {
                    maxByteRatio: 0.9,
                    pages: [
                        {
                            pageNumber: 1,
                            replacement: 0,
                            replacementPageNumber: 1,
                        },
                    ],
                },
                [new Uint8Array(await replacement.save())],
            ),
        ) as { length: number; data: Uint8Array; report: { pages: Array<{ outcome: string }> } };
        expect(result.report.pages[0]?.outcome).toBe(outcome);
        expect(result.length).toBe(0);
        expect(result.data.byteLength).toBe(0);
    });

    it('replaces a scanned page image from an attached replacement PDF', async () => {
        const jpeg = await readFile(join(process.cwd(), 'tests/fixtures/electron/early-print/breviary-1677-rubrics.jpg'));
        const scan = await PDFDocument.create();
        scan.addPage([200, 218]).drawImage(await scan.embedJpg(jpeg), {
            x: 0,
            y: 0,
            width: 200,
            height: 218,
        });
        const data = new Uint8Array(await scan.save());
        // A compact re-encoding of the page; a filled page view stands in for it.
        const replacement = await PDFDocument.create();
        replacement.addPage([200, 218]).drawRectangle({
            x: 0,
            y: 0,
            width: 200,
            height: 218,
            color: rgb(0.9, 0.9, 0.9),
        });
        const replacementData = new Uint8Array(await replacement.save());
        const instructions = {
            maxByteRatio: 0.9,
            pages: [
                {
                    pageNumber: 1,
                    replacement: 0,
                    replacementPageNumber: 1,
                },
            ],
        };

        const replaced = requireAppended(await runAppendedRevision('replacePageImagesFile', data, instructions, [replacementData])) as {
            length: number;
            data: Uint8Array;
            report: { pages: Array<{ outcome: string }> };
        };
        expect(replaced.report.pages.map((page) => page.outcome)).toEqual(['replaced']);
        expect(replaced.length).toBe(replaced.data.byteLength);
        expect(replaced.data.byteLength).toBeGreaterThan(0);
        const saved = new Uint8Array(data.byteLength + replaced.data.byteLength);
        saved.set(data);
        saved.set(replaced.data, data.byteLength);
        expect((await PDFDocument.load(saved)).getPageCount()).toBe(1);

        await expect(runAppendedRevision('replacePageImagesFile', data, instructions)).resolves.toMatchObject({
            status: 'failed',
            error: { message: expect.stringContaining('does not carry') },
        });
        const core = await loadCoreWithWasm();
        await expect(
            core.overlayPdfTextLayers(data, data, {
                pages: [
                    {
                        sourcePageIndex: 0,
                        outputPageIndex: 0,
                        matrix: [0, 0, 0, 0, 0, 0],
                    },
                ],
            }),
        ).rejects.toThrow('invertible');
    });

    it('rejects delete-all through native page-ops WASM before saving a zero-page PDF', async () => {
        const basePdf = await createPdf({ pageWidths: [200] });
        const wasm = await loadWasmRunner();

        expect(await wasm.structure({ kind: 'delete', pages: [1] }, [basePdf])).toMatchObject({
            status: 'failed',
            error: { message: 'deletePages: cannot delete every page' },
        });
    });
    it.each(['success', 'native-error', 'throw', 'malformed-success'] as const)(
        'clears encoded password bytes before releasing WASM memory on %s',
        async (outcome) => {
            vi.resetModules();
            vi.stubGlobal('location', { href: 'https://viewer.test/workspace' });
            vi.stubGlobal(
                'fetch',
                vi.fn(async () => new Response(new ArrayBuffer(8))),
            );
            const wasm = createFailingPageOpsWasmExports(
                JSON.stringify({
                    code: 'needs-password',
                    message: 'Password required',
                }),
            );
            const password = '秘密-transient-password';
            const passwordBytes = new TextEncoder().encode(password);
            let encodedJs: Uint8Array | undefined;
            const nativeEncode = TextEncoder.prototype.encode;
            vi.spyOn(TextEncoder.prototype, 'encode').mockImplementation(function (this: TextEncoder, value) {
                const encoded = nativeEncode.call(this, value);
                if (value === password) {
                    encodedJs = encoded;
                }
                return encoded;
            });
            let encodedBefore: Uint8Array | undefined;
            let encodedAtRelease: Uint8Array | undefined;
            wasm.exports.evb_pdf_page_ops_run.mockImplementation((pointer: number, length: number) => {
                encodedBefore = new Uint8Array(
                    wasm.exports.memory.buffer,
                    pointer + length - passwordBytes.byteLength,
                    passwordBytes.byteLength,
                ).slice();
                if (outcome === 'throw') {
                    throw new Error('Writer failed');
                }
                if (outcome === 'success') {
                    const report = new TextEncoder().encode(
                        JSON.stringify({
                            format: 'evb-pdf-decrypt',
                            schemaVersion: 1,
                            outcome: 'opened',
                            wasEncrypted: false,
                            revision: null,
                        }),
                    );
                    const output = new Uint8Array(8 + report.byteLength);
                    const view = new DataView(output.buffer);
                    view.setUint32(0, 5, true);
                    view.setUint32(4, report.byteLength, true);
                    output.set(report, 8);
                    new Uint8Array(wasm.exports.memory.buffer, 4096, output.length).set(output);
                    wasm.exports.evb_pdf_page_ops_output_ptr.mockReturnValue(4096);
                    wasm.exports.evb_pdf_page_ops_output_len.mockReturnValue(output.length);
                    return 0;
                }
                return outcome === 'malformed-success' ? 0 : -7;
            });
            wasm.exports.evb_pdf_page_ops_free.mockImplementation((pointer: number, length: number) => {
                encodedAtRelease = new Uint8Array(
                    wasm.exports.memory.buffer,
                    pointer + length - passwordBytes.byteLength,
                    passwordBytes.byteLength,
                ).slice();
            });
            vi.stubGlobal('WebAssembly', {
                Memory: NativeWebAssembly.Memory,
                instantiate: vi.fn(async () => ({ instance: { exports: wasm.exports } })),
            });
            const { tryRunBrowserPageOpsWithWasm } = await import('@app/platform/browser-api/tryRunBrowserPageOpsWithWasm');
            const result = await tryRunBrowserPageOpsWithWasm('decrypt', {
                source: new Blob([new Uint8Array([1])]),
                password,
            });
            expect(result).toMatchObject(
                outcome === 'success'
                    ? {
                          format: 'evb-pdf-decrypt',
                          schemaVersion: 1,
                          outcome: 'opened',
                          wasEncrypted: false,
                          revision: null,
                      }
                    : { status: 'failed' },
            );
            expect(encodedBefore).toEqual(passwordBytes);
            expect(encodedAtRelease).toEqual(new Uint8Array(passwordBytes.byteLength));
            expect(encodedJs).toEqual(new Uint8Array(passwordBytes.byteLength));
        },
    );

    it('renders a different equal-length revision under a session ID once its close has dropped the old parse', async () => {
        // Two revisions whose files differ only in their pixels: the engine knows a session by its source's
        // length, so an ID must be closed before any other revision may use it (and the browser never reuses one).
        const buildRevision = async (shade: number) => {
            const pdfDocument = await PDFDocument.create({ updateMetadata: false });
            const page = pdfDocument.addPage([72, 72]);
            const image = pdfDocument.context.register(
                pdfDocument.context.stream(new Uint8Array(8 * 8).fill(shade), {
                    Type: 'XObject',
                    Subtype: 'Image',
                    Width: 8,
                    Height: 8,
                    ColorSpace: 'DeviceGray',
                    BitsPerComponent: 8,
                }),
            );
            page.node.setXObject(PDFName.of('Im0'), image);
            page.node.set(PDFName.of('Contents'), pdfDocument.context.register(pdfDocument.context.stream('q 72 0 0 72 0 0 cm /Im0 Do Q')));
            return new Uint8Array(await pdfDocument.save({ useObjectStreams: false }));
        };
        const dark = await buildRevision(0x20);
        const light = await buildRevision(0xd0);
        expect(dark.byteLength).toBe(light.byteLength);
        expect(dark).not.toEqual(light);
        const wasm = await loadRangeWasmRunner();
        const engine = await import('@app/platform/browser/pdfPageEngine');
        const request = { pageNumber: 1, dpi: 72, renderBox: 'cropBox', maxPixels: 1_000_000 } as const;
        const render = async (bytes: Uint8Array, sessionId?: number) => {
            const rendered = await wasm.run('renderScanCleanupRaster', {
                source: rangeBlob(bytes),
                ...(sessionId === undefined ? {} : { sessionId }),
                request,
            });
            if (isBrowserPageOpsWasmFailure(rendered) || rendered.report.status !== 'rendered') {
                throw new Error(`raster failed: ${JSON.stringify(rendered)}`);
            }
            return rendered.data;
        };
        const darkRaster = await render(dark);
        const lightRaster = await render(light);
        expect(darkRaster).not.toEqual(lightRaster);

        expect(await render(dark, 21)).toEqual(darkRaster);
        expect(isBrowserPageOpsWasmFailure(await engine.inspectScanCleanupPdfFile({ closeSession: 21 }))).toBe(false);
        expect(await render(light, 21)).toEqual(lightRaster);
        // A second revision under its own ID never meets the first's parse.
        expect(await render(dark, 22)).toEqual(darkRaster);
        expect(await render(light, 23)).toEqual(lightRaster);
    });

    it('refuses a range-backed raster without FileReaderSync instead of reading the Blob whole', async () => {
        const wasm = await loadWasmRunner();
        vi.stubGlobal('FileReaderSync', undefined);
        const source = new RangeBlob(5 * 1024 * 1024 * 1024, () => {
            throw new Error('A refused raster reads nothing');
        });

        const result = await wasm.run('renderScanCleanupRaster', {
            source,
            request: { pageNumber: 1, dpi: 72, renderBox: 'cropBox', maxPixels: 4_000_000 },
        });

        expect(result).toMatchObject({ status: 'failed', error: { code: 'invalid-request' } });
        expect(source.log.wholeReads).toBe(0);
        expect(source.log.slices).toHaveLength(0);
    });

    it('repairs eligible page-tree defects natively via repairPageTree and refuses sole-freed-kid as no-pages', async () => {
        const buildClassicPdf = (objects: Array<[number, string]>, freeIds: number[] = []) => {
            const chunks: string[] = ['%PDF-1.7\n'];
            let offset = chunks[0]!.length;
            const maxNum = Math.max(...objects.map(([n]) => n), ...freeIds, 0);
            const offsets = new Map<number, number>();
            for (const [num, body] of objects) {
                offsets.set(num, offset);
                const chunk = `${num} 0 obj\n${body}\nendobj\n`;
                chunks.push(chunk);
                offset += chunk.length;
            }
            const xrefOffset = offset;
            const size = maxNum + 1;
            const xrefLines = [`xref\n0 ${size}\n0000000000 65535 f \n`];
            for (let num = 1; num < size; num += 1) {
                if (freeIds.includes(num)) {
                    xrefLines.push('0000000000 00001 f \n');
                } else {
                    const objOffset = offsets.get(num);
                    xrefLines.push(objOffset === undefined ? '0000000000 65535 f \n' : `${String(objOffset).padStart(10, '0')} 00000 n \n`);
                }
            }
            chunks.push(...xrefLines, `trailer\n<< /Size ${size} /Root 1 0 R >>\nstartxref\n${xrefOffset}\n%%EOF\n`);
            return new TextEncoder().encode(chunks.join(''));
        };

        const wasm = await loadWasmRunner();

        // count-over -> repairable(page-tree) -> repairPageTree returns incremental tail -> composed Blob is appendable.
        const countOverBytes = buildClassicPdf([
            [1, '<< /Type /Catalog /Pages 2 0 R >>'],
            [2, '<< /Type /Pages /Kids [3 0 R] /Count 3 >>'],
            [3, '<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 100] /Resources << >> >>'],
        ]);
        const countOverBlob = new Blob([countOverBytes]);
        expect(await wasm.run('appendAdmission', { source: countOverBlob })).toEqual({
            verdict: 'repairable',
            repairKind: 'page-tree',
            reason: expect.stringContaining('root /Count'),
        });
        const repaired = await wasm.run('repairPageTree', { source: countOverBlob });
        expect(isBrowserPageOpsWasmFailure(repaired)).toBe(false);
        if (!isBrowserPageOpsWasmFailure(repaired)) {
            expect(repaired.pageCount).toBe(1);
            expect(repaired.data.byteLength).toBeGreaterThan(0);
            const composed = new Blob([countOverBlob, repaired.data as Uint8Array<ArrayBuffer>]);
            expect(await wasm.run('appendAdmission', { source: composed })).toEqual({
                verdict: 'appendable',
                reason: null,
            });
        }

        // L-26 sole freed kid -> repairable(page-tree) -> repairPageTree fails with typed `no-pages`.
        const soleFreeBytes = buildClassicPdf(
            [
                [1, '<< /Type /Catalog /Pages 2 0 R >>'],
                [2, '<< /Type /Pages /Kids [3 0 R] /Count 1 >>'],
            ],
            [3],
        );
        const soleFreeBlob = new Blob([soleFreeBytes]);
        expect(await wasm.run('appendAdmission', { source: soleFreeBlob })).toEqual({
            verdict: 'repairable',
            repairKind: 'page-tree',
            reason: expect.stringContaining('invalid or null'),
        });
        expect(await wasm.run('repairPageTree', { source: soleFreeBlob })).toEqual({
            status: 'failed',
            error: expect.objectContaining({ code: 'no-pages' }),
        });
    });

    it('mints distinct 16-byte trailer IDs across repeated browser WASM extracts and aborts on entropy failure', async () => {
        const readLastTrailerIds = (bytes: Uint8Array): [string, string] => {
            const text = new TextDecoder('latin1').decode(bytes);
            const matches = [...text.matchAll(/\/ID\s*\[\s*<([0-9a-fA-F]+)>\s*<([0-9a-fA-F]+)>\s*\]/gu)];
            const last = matches.at(-1);
            expect(last, 'expected trailer /ID array in PDF output').toBeTruthy();
            return [last![1]!.toLowerCase(), last![2]!.toLowerCase()];
        };

        const srcId0 = '0123456789abcdef0123456789abcdef';
        const srcId1 = 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa';
        const chunks = [
            '%PDF-1.4\n%\xE2\xE3\xCF\xD3\n',
            '1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n',
            '2 0 obj\n<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 >>\nendobj\n',
            '3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 100] >>\nendobj\n',
            '4 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 100] >>\nendobj\n',
        ];
        let pos = chunks[0]!.length;
        const offsets = [0];
        for (let i = 1; i < chunks.length; i += 1) {
            offsets.push(pos);
            pos += chunks[i]!.length;
        }
        const xrefStart = pos;
        let xref = `xref\n0 ${chunks.length}\n0000000000 65535 f \n`;
        for (let i = 1; i < chunks.length; i += 1) {
            xref += `${String(offsets[i]!).padStart(10, '0')} 00000 n \n`;
        }
        xref += `trailer\n<< /Size ${chunks.length} /Root 1 0 R /ID [<${srcId0.toUpperCase()}><${srcId1.toUpperCase()}>] >>\nstartxref\n${xrefStart}\n%%EOF\n`;
        chunks.push(xref);
        const sourceBytes = new Uint8Array(Buffer.from(chunks.join(''), 'latin1'));

        // Reorder preserves ID[0] and mints a fresh non-zero 16-byte ID[1].
        const wasm1 = await loadWasmRunner();
        const reordered = await wasm1.structure({ kind: 'reorder', pages: [2, 1] }, [sourceBytes]);
        assertSuccessfulWasmMutation(reordered);
        const [reordId0, reordId1] = readLastTrailerIds(reordered.data);
        expect(reordId0).toBe(srcId0);
        expect(reordId1).toMatch(/^[0-9a-f]{32}$/u);
        expect(reordId1).not.toBe('0'.repeat(32));
        expect(reordId1).not.toBe(srcId1);

        // Two extracts across fresh WASM module instances produce distinct non-zero 16-byte equal pairs.
        const ext1 = await wasm1.structure({ kind: 'extract', pages: [1] }, [sourceBytes]);
        assertSuccessfulWasmMutation(ext1);
        const wasm2 = await loadWasmRunner();
        const ext2 = await wasm2.structure({ kind: 'extract', pages: [1] }, [sourceBytes]);
        assertSuccessfulWasmMutation(ext2);
        const [ext1Id0, ext1Id1] = readLastTrailerIds(ext1.data);
        const [ext2Id0, ext2Id1] = readLastTrailerIds(ext2.data);
        expect(ext1Id0).toBe(ext1Id1);
        expect(ext2Id0).toBe(ext2Id1);
        expect(ext1Id0).toMatch(/^[0-9a-f]{32}$/u);
        expect(ext2Id0).toMatch(/^[0-9a-f]{32}$/u);
        expect(ext1Id0).not.toBe('0'.repeat(32));
        expect(ext2Id0).not.toBe('0'.repeat(32));
        expect(ext1Id0).not.toBe(srcId0);
        expect(ext2Id0).not.toBe(srcId0);
        expect(ext1Id0).not.toBe(ext2Id0);

        // Indirect /ID array and indirect first element preserve ID[0] across browser targeted rotation.
        const indId0 = '00ff01aa';
        const indId1 = '987654';
        const { appendPdfMutationsToBytes } = await import('@app/platform/browser/pdfPageEngine');
        for (const indirectElement of [false, true]) {
            const indChunks = [
                '%PDF-1.4\n%\xE2\xE3\xCF\xD3\n',
                '1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n',
                '2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj\n',
                '3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 100] >>\nendobj\n',
                indirectElement
                    ? `4 0 obj\n<${indId0.toUpperCase()}>\nendobj\n`
                    : `4 0 obj\n[<${indId0.toUpperCase()}> <${indId1.toUpperCase()}>]\nendobj\n`,
            ];
            let p = indChunks[0]!.length;
            const offs = [0];
            for (let i = 1; i < indChunks.length; i += 1) {
                offs.push(p);
                p += indChunks[i]!.length;
            }
            const trailerId = indirectElement ? `[4 0 R <${indId1.toUpperCase()}>]` : '4 0 R';
            let x = `xref\n0 ${indChunks.length}\n0000000000 65535 f \n`;
            for (let i = 1; i < indChunks.length; i += 1) {
                x += `${String(offs[i]!).padStart(10, '0')} 00000 n \n`;
            }
            x += `trailer\n<< /Size ${indChunks.length} /Root 1 0 R /ID ${trailerId} >>\nstartxref\n${p}\n%%EOF\n`;
            indChunks.push(x);
            const indBytes = new Uint8Array(Buffer.from(indChunks.join(''), 'latin1'));
            const rotated = await appendPdfMutationsToBytes(indBytes, {
                mutations: normalizePdfNativeMutationSet({ pageRotations: [{ pageIndex: requirePageIndex(0), angle: 90 }] }, 'test'),
                modifiedAt: 'D:20261203000000Z',
            });
            expect(isBrowserPageOpsWasmFailure(rotated)).toBe(false);
            if (!isBrowserPageOpsWasmFailure(rotated)) {
                const [rId0, rId1] = readLastTrailerIds(rotated.data);
                expect(rId0).toBe(indId0);
                expect(rId1).toMatch(/^[0-9a-f]{32}$/u);
                expect(rId1).not.toBe(indId1);
            }
        }

        // Failed browser entropy fails cleanly with native-failure before publishing.
        const randomSpy = vi.spyOn(crypto, 'getRandomValues').mockImplementation(() => {
            throw new Error('entropy unavailable');
        });
        try {
            const failed = await wasm2.structure({ kind: 'extract', pages: [1] }, [sourceBytes]);
            expect(failed).toEqual({
                status: 'failed',
                error: expect.objectContaining({ code: 'native-failure' }),
            });
        } finally {
            randomSpy.mockRestore();
        }
    });

    it('hashes a source by range with exact node:crypto SHA-256 parity', async () => {
        const wasm = await loadWasmRunner();
        const chunk = 1024 * 1024;
        for (const bytes of [
            new Uint8Array(0),
            new TextEncoder().encode('abc'),
            Uint8Array.from({ length: 2 * chunk + 17 }, (_, index) => (index * 31) % 251),
        ]) {
            expect(await wasm.run('sha256SourceFile', { source: new Blob([bytes]) })).toEqual({
                sha256: createHash('sha256').update(bytes).digest('hex'),
                byteLength: bytes.byteLength,
            });
        }
    });

    it('classifies eligible scan pages vs ineligible born-digital pages through the WASM file route', async () => {
        const wasm = await loadWasmRunner();
        const scanBytes = new Uint8Array(await readFile(join(process.cwd(), 'tests/fixtures/optimize-searchable-ccitt.pdf')));
        const photoBytes = new Uint8Array(await readFile(join(process.cwd(), 'tests/fixtures/optimize-typeset-photo.pdf')));

        const mixed = await PDFDocument.create();
        const font = await mixed.embedFont(StandardFonts.Helvetica);
        const textPage = mixed.addPage([612, 792]);
        textPage.drawText('Visible digital text', {
            x: 72,
            y: 700,
            size: 12,
            font,
        });
        const [scanPage] = await mixed.copyPages(await PDFDocument.load(scanBytes), [0]);
        mixed.addPage(scanPage);
        const [photoPage] = await mixed.copyPages(await PDFDocument.load(photoBytes), [0]);
        mixed.addPage(photoPage);
        const blankPage = mixed.addPage([200, 100]);
        blankPage.drawRectangle({
            x: 10,
            y: 10,
            width: 50,
            height: 50,
            color: rgb(0, 0, 0),
        });
        const mixedBlob = new Blob([new Uint8Array(await mixed.save())]);

        const all = await wasm.run('classifyPageImages', {
            source: mixedBlob,
            pages: [],
        });
        // A CCITT scan page is eligible for rendering again but not for direct recompression,
        // which admits JPEG and 8-bit Flate images only.
        expect(all).toEqual({
            format: 'evb-pdf-classify-page-images',
            pageCount: 4,
            pages: [
                {
                    pageNumber: 1,
                    outcome: 'visible-text',
                    sourceDpi: null,
                    directRecompressEligible: false,
                },
                {
                    pageNumber: 2,
                    outcome: 'eligible',
                    sourceDpi: 400,
                    directRecompressEligible: false,
                },
                {
                    pageNumber: 3,
                    outcome: 'visible-text',
                    sourceDpi: null,
                    directRecompressEligible: false,
                },
                {
                    pageNumber: 4,
                    outcome: 'visible-drawing',
                    sourceDpi: null,
                    directRecompressEligible: false,
                },
            ],
        });

        const subset = await wasm.run('classifyPageImages', {
            source: mixedBlob,
            pages: [4, 2],
        });
        expect(subset).toEqual({
            format: 'evb-pdf-classify-page-images',
            pageCount: 4,
            pages: [
                {
                    pageNumber: 4,
                    outcome: 'visible-drawing',
                    sourceDpi: null,
                    directRecompressEligible: false,
                },
                {
                    pageNumber: 2,
                    outcome: 'eligible',
                    sourceDpi: 400,
                    directRecompressEligible: false,
                },
            ],
        });
    });
});
