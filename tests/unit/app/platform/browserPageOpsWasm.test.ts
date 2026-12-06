import {browserWasmPath} from '@app/platform/browser/browserWasmAssets';
import {createHash} from 'node:crypto';
import {readFile} from 'node:fs/promises';
import {join} from 'node:path';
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
    PDFOperator,
    PDFOperatorNames,
    PDFRef,
    PDFRawStream,
    PDFString,
    rgb,
    StandardFonts,
} from 'pdf-lib';

import {beforeEach, describe, expect, it, vi} from 'vitest';
import * as v from 'valibot';
import type {IPageGeometry} from '@contracts/shared';
import {PDF_BOOKMARK_RECOVERY_ENTRY_SCHEMA} from '@contracts/pdfBookmarkEntry';
import {isBrowserPageOpsWasmFailure, type IPageMutationWorkerResult} from '@contracts/browserPageOpsWorker';
import type {IBrowserPageOpsWasmFailure} from '@app/platform/browser-api/tryRunBrowserPageOpsWithWasm';
import type {TPageStructureEdit} from '@app/platform/browser/pdfPageEngine';
import {
    SPLIT_PAGES_INSTRUCTIONS_SCHEMA,
    OVERLAY_TEXT_INSTRUCTIONS_SCHEMA,
    RECOMPRESS_IMAGES_INSTRUCTIONS_SCHEMA,
    REPLACE_PAGE_IMAGES_INSTRUCTIONS_SCHEMA,
} from '@contracts/browserPageOpsWriters';
import {decodeBrowserPdfAnnotationsOutput} from '@app/platform/browser-api/decodeBrowserPdfAnnotationsOutput';
import {PDF_ANNOTATION_PARSE_MAX_ENTRIES, PDF_ANNOTATION_PARSE_MAX_LINE_BYTES} from '@contracts/pdfAnnotationParseTypes';
import {normalizePdfNativeMutationSet} from '@contracts/nativePdfMutations';
import {requirePageIndex} from '@contracts/pageNumbers';
import {readPdfCatalogWithPdfjs} from '@tests/e2e/electron/helpers/fixtures';
import {decodePdfPageSizeRecord} from '@evb/scan-cleanup/core/policy/scanCleanupRasterPolicy';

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

async function createPdf(options: {pageWidths: number[]; cropSecondPage?: boolean; rotateSecondPage?: boolean}) {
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
    const {context} = pdfDocument;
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
    const pageLabels = context.register(context.obj({Nums: [0, decimalLabels, 1, romanLabels]}));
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
                ...(index > 0 ? {Prev: items[index - 1]} : {}),
                ...(index + 1 < items.length ? {Next: items[index + 1]} : {}),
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
    const catalog = await wasm.run('readCatalog', {source: new Blob([data.slice()])});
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
    slices: Array<{start: number; end: number}>;
    wholeReads: number;
}

/**
 * A Blob read only by range, as `FileReaderSync` reads a slice of one in a worker: whole reads are refused and
 * counted, and every slice is logged. `readAt` supplies the bytes, so a multi-GiB document can be synthesized.
 */
class RangeBlob extends Blob {
    public constructor(
        private readonly length: number,
        private readonly readAt: (start: number, end: number) => Uint8Array,
        public readonly log: IRangeReadLog = {slices: [], wholeReads: 0},
        private readonly offset = 0,
    ) {
        super([]);
    }

    public override get size() {
        return this.length;
    }

    public override slice(start = 0, end = this.length) {
        const from = Math.max(0, Math.min(this.length, start));
        const to = Math.max(from, Math.min(this.length, end));
        this.log.slices.push({start: this.offset + from, end: this.offset + to});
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

/** An exact 1x1 P6 raster, as the engine frames it, for fake workers to answer with. */
function framedP6Pixel() {
    const data = new Uint8Array([...new TextEncoder().encode('P6\n1 1\n255\n'), 1, 2, 3]);
    return {data, report: renderedReportOf(data)};
}

async function stubSuccessfulWasmFetch() {
    vi.stubGlobal('location', {href: 'https://viewer.test/workspace'});
    vi.stubGlobal('WebAssembly', NativeWebAssembly);
    const wasmBytes = await readFile(join(process.cwd(), 'public/wasm/evb-pdf-page-ops.wasm'));
    const fetchMock = vi.fn(async () => new Response(toArrayBuffer(wasmBytes)));
    vi.stubGlobal('fetch', fetchMock);
    return fetchMock;
}

function createFailingPageOpsWasmExports(errorText: string) {
    const memory = new NativeWebAssembly.Memory({initial: 1});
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
            for (const {source, from, length, at} of copies) {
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
    const {OPERATION_CODES} = await import('@contracts/browserPageOpsWasm.generated');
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
    return {...result, data: sink.finish(result.length)!.slice(0, result.length)};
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
                        mutations: {pageCropRemovals: [requirePageIndex(0)]},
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
                ? await wasm.structure({kind: 'delete', pages: [2]}, [data])
                : await wasm.structure({kind: 'extract', pages: [1]}, [data]);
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
                    ? await wasm.structure({kind: 'reorder', pages: [2, 1]}, [data])
                    : await wasm.structure(
                          {kind: operation === 'extractPages' ? 'extract' : 'delete', pages: [operation === 'extractPages' ? 1 : 2]},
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

    it.each(['StructTreeRoot', 'OCProperties'])('combines PDFs with %s in either source position', async (key) => {
        const source = await PDFDocument.load(
            await readFile(join(process.cwd(), 'tests/fixtures/electron/pdf-preservation/layers-and-tags.pdf')),
        );
        source.catalog.delete(PDFName.of(key === 'StructTreeRoot' ? 'OCProperties' : 'StructTreeRoot'));
        const feature = new Uint8Array(await source.save());
        const ordinary = await createPdf({pageWidths: [200]});
        const wasm = await loadWasmRunner();
        for (const documents of [
            [feature, ordinary],
            [ordinary, feature],
        ]) {
            const result = await wasm.structure({kind: 'merge'}, documents);
            expect(result).toMatchObject({pageCount: 2});
            assertSuccessfulWasmMutation(result);
            expect((await PDFDocument.load(result.data)).getPageCount()).toBe(2);
        }
    });

    it('preserves tagged page subsets and accepts insertion from either source', async () => {
        const data = new Uint8Array(await readFile(join(process.cwd(), 'tests/fixtures/electron/pdf-preservation/tagged.pdf')));
        const ordinary = await createPdf({pageWidths: [200]});
        const wasm = await loadWasmRunner();
        const results = [
            await wasm.structure({kind: 'delete', pages: [2]}, [data]),
            await wasm.structure({kind: 'extract', pages: [1]}, [data]),
            await wasm.structure({kind: 'reorder', pages: [2, 1]}, [data]),
            await wasm.structure({kind: 'insert', afterPage: 1}, [data, ordinary]),
            await wasm.structure({kind: 'insert', afterPage: 1}, [ordinary, data]),
            await wasm.structure({kind: 'insert', afterPage: 1}, [data, data]),
        ];
        for (const [index, result] of results.entries()) {
            const count = [1, 1, 2, 3, 3, 4][index];
            expect(result).toMatchObject({pageCount: count});
            assertSuccessfulWasmMutation(result);
            expect((await PDFDocument.load(result.data)).getPageCount()).toBe(count);
        }
    });

    it('judges only the live append-admission allocation with its matching pointer and length', async () => {
        const bytes = await createPdf({pageWidths: [200]});
        const module = await NativeWebAssembly.compile(await readFile(join(process.cwd(), 'public/wasm/evb-pdf-page-ops.wasm')));
        const {exports} = await NativeWebAssembly.instantiate(module, {
            evb_host: Object.fromEntries(NativeWebAssembly.Module.imports(module).map(({name}) => [name, () => -1])),
        });
        const memory = exports.memory;
        const alloc = exports.evb_pdf_page_ops_alloc;
        const free = exports.evb_pdf_page_ops_free;
        const admit = exports.evb_pdf_page_ops_append_admission;
        if (
            !(memory instanceof NativeWebAssembly.Memory) ||
            typeof alloc !== 'function' ||
            typeof free !== 'function' ||
            typeof admit !== 'function'
        ) {
            throw new Error('Missing append-admission WASM exports');
        }
        const pointer = Number(alloc(bytes.byteLength));
        try {
            new Uint8Array(memory.buffer, pointer, bytes.byteLength).set(bytes);
            expect(admit(pointer, bytes.byteLength - 1)).toBe(-1);
            expect(admit(pointer + 1, bytes.byteLength)).toBe(-1);
            expect(admit(pointer, bytes.byteLength)).toBe(0);
        } finally {
            free(pointer, bytes.byteLength);
        }
    });

    it('returns a reopenable source-free text appearance and its native fit', async () => {
        const {run} = await loadWasmRunner();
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
        expect(result.textBoxes[0]).toMatchObject({stableKey: 'browser-appearance'});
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
                Resources: {Font: {F1: font}},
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
                AP: {N: appearance},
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
            mutations: normalizePdfNativeMutationSet({textBoxes: [mutation]}, 'Browser appearance edit'),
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
                        originalAppearance: {sourceAnnotationId: annotation.toString()},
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
            const input = await createPdf({pageWidths: [200]});
            const original = input.slice();
            const mutations = normalizePdfNativeMutationSet(
                {
                    freeTextNotes: Array.from({length: 257}, (_, index) => ({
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
                expect(result).toMatchObject({status: 'failed'});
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
            const texts = Array.from({length: annotations.size()}, (_, index) => annotations.lookup(index, PDFDict))
                .filter((annotation) => annotation.get(PDFName.of('Subtype')) === PDFName.of('Text'))
                .map((annotation) => annotation.lookup(PDFName.of('Contents'), PDFString, PDFHexString).decodeText());
            expect(texts.sort()).toEqual(mutations.freeTextNotes!.map((note) => note.text).sort());
        },
    );

    it('saves a change that writes no object as the unchanged document', async () => {
        const input = await createPdf({pageWidths: [200]});
        const wasm = await loadWasmRunner();
        const result = await wasm.append(input, {
            mutations: normalizePdfNativeMutationSet(
                {
                    shapes: {
                        totalPages: 1,
                        rewriteShapeState: false,
                        shapes: [],
                        deletedAnnotationIds: [],
                        deletedStableKeys: [],
                    },
                },
                'Browser no-op save',
            ),
            modifiedAt: 'D:20261120000000Z',
        });
        if ('status' in result) {
            throw new Error(`Expected a no-op save: ${JSON.stringify(result)}`);
        }
        expect(result.data).toEqual(input);
        expect(result.identityBindings).toEqual([]);
    });

    it('fails an append whose file reads its appended revision back short instead of hashing a zero-filled tail', async () => {
        const input = await createPdf({pageWidths: [200]});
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
                mutations: {pageRotations: [{pageIndex: requirePageIndex(0), angle: 90}]},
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
        const input = await pdfDoc.save({useObjectStreams: false});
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
            mutations: {pageRotations: [{pageIndex: requirePageIndex(0), angle: 90 as const}]},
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
                freeTextNotes: Array.from({length: 257}, (_, index) => ({
                    stableKey: `multi-block-note-${index}`,
                    pageIndex: index % 128,
                    text: `Multi-block note ${index}`,
                    markerRect: {left: 0.1, top: 0.1, width: 0.1, height: 0.1},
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

    it('keeps one exact live request allocation across repeated awkward lengths', async () => {
        const wasmBytes = await readFile(join(process.cwd(), 'public/wasm/evb-pdf-page-ops.wasm'));
        const module = new NativeWebAssembly.Module(toArrayBuffer(wasmBytes));
        const instance = await NativeWebAssembly.instantiate(module, {
            evb_host: Object.fromEntries(NativeWebAssembly.Module.imports(module).map(({name}) => [name, () => -1])),
        });
        const memory = instance.exports.memory;
        const allocationAbiVersion = instance.exports.evb_wasm_request_allocation_abi_version;
        const alloc = instance.exports.evb_pdf_page_ops_alloc;
        const free = instance.exports.evb_pdf_page_ops_free;
        if (
            !(memory instanceof NativeWebAssembly.Memory) ||
            typeof allocationAbiVersion !== 'function' ||
            typeof alloc !== 'function' ||
            typeof free !== 'function'
        ) {
            throw new Error('Page operation WASM allocation exports are missing');
        }
        expect(allocationAbiVersion()).toBe(1);

        for (const length of [1, 3, 17, 257, 1021, 4093]) {
            const pointer = alloc(length);
            expect(pointer).not.toBe(0);
            expect(alloc(1)).toBe(0);
            new Uint8Array(memory.buffer, pointer >>> 0, length).fill(0xa5);
            free(pointer, length);
        }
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
        const data = await pdfDocument.save({useObjectStreams: false});

        const inspected = await wasm.run('inspectScanCleanupPdf', {
            data,
            pages: [],
        });
        if (inspected === null || 'status' in inspected) {
            throw new Error('inspection failed');
        }
        expect(inspected.pages.map((page) => Reflect.get(page, 'rasterInventoryComplete'))).toEqual([false, true]);
    });

    it('inspects a Blob in bounded page windows without reading image sample payloads', async () => {
        await loadWasmRunner();
        const engine = await import('@app/platform/browser/pdfPageEngine');
        const pdfDocument = await PDFDocument.create();
        const imagePayload = new Uint8Array(512 * 1024).fill(0x5a);
        const imageRef = pdfDocument.context.register(
            pdfDocument.context.stream(imagePayload, {
                Type: 'XObject',
                Subtype: 'Image',
                Width: 400,
                Height: 200,
                BitsPerComponent: 8,
                ColorSpace: 'DeviceRGB',
                Filter: 'JPXDecode',
            }),
        );
        for (let index = 0; index < 3; index += 1) {
            const page = pdfDocument.addPage([200, 100]);
            const xObjectName = page.node.newXObject('Im0', imageRef);
            page.pushOperators(
                ...Array.from([
                    PDFOperator.of(PDFOperatorNames.PushGraphicsState),
                    PDFOperator.of(PDFOperatorNames.ConcatTransformationMatrix, [
                        PDFNumber.of(200),
                        PDFNumber.of(0),
                        PDFNumber.of(0),
                        PDFNumber.of(100),
                        PDFNumber.of(0),
                        PDFNumber.of(0),
                    ]),
                    drawObject(xObjectName),
                    PDFOperator.of(PDFOperatorNames.PopGraphicsState),
                ]),
            );
        }
        const pdfBytes = new Uint8Array(await pdfDocument.save({useObjectStreams: false}));
        // Locate the large image sample payload in the serialized PDF so we can prove
        // inspectScanCleanupPdfFile never slices into its interior.
        let payloadOffset = -1;
        for (let i = 0; i <= pdfBytes.byteLength - 64; i += 1) {
            let match = true;
            for (let j = 0; j < 64; j += 1) {
                if (pdfBytes[i + j] !== 0x5a) {
                    match = false;
                    break;
                }
            }
            if (match) {
                payloadOffset = i;
                break;
            }
        }
        expect(payloadOffset).toBeGreaterThan(0);
        // Leave >64 KiB margins on both ends for createSyncBlobSource's 64 KiB block reads
        // around the PDF header/object dict and the tail startxref scan.
        const guardedStart = payloadOffset + 70_000;
        const guardedEnd = payloadOffset + imagePayload.byteLength - 70_000;
        expect(guardedEnd).toBeGreaterThan(guardedStart);

        class GuardedSyncBlob extends Blob {
            public constructor(
                public readonly content: Uint8Array,
                public readonly startOffset = 0,
            ) {
                super([content as Uint8Array<ArrayBuffer>]);
            }

            public override slice(start = 0, end = this.size) {
                const clampedStart = Math.max(0, Math.min(this.size, start));
                const clampedEnd = Math.max(clampedStart, Math.min(this.size, end));
                const sliceStart = this.startOffset + clampedStart;
                const sliceEnd = this.startOffset + clampedEnd;
                if (sliceStart < guardedEnd && sliceEnd > guardedStart) {
                    throw new Error(`inspectScanCleanupPdfFile read image sample payload range ${sliceStart}..${sliceEnd}`);
                }
                return new GuardedSyncBlob(this.content.subarray(clampedStart, clampedEnd), sliceStart);
            }

            public override arrayBuffer(): Promise<ArrayBuffer> {
                throw new Error('inspectScanCleanupPdfFile must never call Blob.arrayBuffer()');
            }
        }

        vi.stubGlobal(
            'FileReaderSync',
            class {
                public readAsArrayBuffer(blob: Blob) {
                    if (!(blob instanceof GuardedSyncBlob)) {
                        throw new TypeError('Expected GuardedSyncBlob slice');
                    }
                    return blob.content.slice().buffer;
                }
            },
        );
        try {
            const guardedBlob = new GuardedSyncBlob(pdfBytes);

            const sessionId = 42;
            const window1 = await engine.inspectScanCleanupPdfFile({
                source: guardedBlob,
                pageRange: {firstPage: 1, lastPage: 2},
                sessionId,
            });
            if (isBrowserPageOpsWasmFailure(window1)) {
                throw new Error(`inspectScanCleanupPdfFile window1 failed: ${window1.error.message}`);
            }
            expect(window1.pageCount).toBe(3);
            expect(window1.pages.map((page) => Reflect.get(page, 'pageNumber'))).toEqual([1, 2]);
            expect(window1.pages[0]).toMatchObject({
                rasterInventoryComplete: true,
            });
            const firstPageUses = Reflect.get(window1.pages[0]!, 'rasterUses') as Array<Record<string, unknown>>;
            expect(firstPageUses[0]).toMatchObject({
                kind: 'image',
                widthPx: 400,
                heightPx: 200,
                xPpi: 144,
                yPpi: 144,
                filters: ['JPXDecode'],
                encoding: 'jpx',
                streamLength: imagePayload.byteLength,
            });

            const window2 = await engine.inspectScanCleanupPdfFile({
                source: guardedBlob,
                pageRange: {firstPage: 3, lastPage: 4},
                sessionId,
            });
            if (isBrowserPageOpsWasmFailure(window2)) {
                throw new Error(`inspectScanCleanupPdfFile window2 failed: ${window2.error.message}`);
            }
            expect(window2.pageCount).toBe(3);
            expect(window2.pages.map((page) => Reflect.get(page, 'pageNumber'))).toEqual([3]);

            const closed = await engine.inspectScanCleanupPdfFile({
                closeSession: sessionId,
            });
            expect(isBrowserPageOpsWasmFailure(closed)).toBe(false);
        } finally {
            vi.unstubAllGlobals();
        }
    });

    it('refuses to call Blob.arrayBuffer() in inspectScanCleanupPdfFile when FileReaderSync is unavailable (S1)', async () => {
        await loadWasmRunner();
        const engine = await import('@app/platform/browser/pdfPageEngine');
        const arrayBufferSpy = vi.fn(async () => {
            throw new Error('inspectScanCleanupPdfFile must never call Blob.arrayBuffer()');
        });
        const largeBlob = new Proxy(new Blob([new Uint8Array([0x25, 0x50, 0x44, 0x46])]), {
            get(target, prop, receiver) {
                if (prop === 'size') {
                    return 5 * 1024 * 1024 * 1024;
                }
                if (prop === 'arrayBuffer') {
                    return arrayBufferSpy;
                }
                const value = Reflect.get(target, prop, receiver);
                return typeof value === 'function' ? value.bind(target) : value;
            },
        });
        vi.stubGlobal('FileReaderSync', undefined);
        try {
            const result = await engine.inspectScanCleanupPdfFile({
                source: largeBlob,
                pageRange: {firstPage: 1, lastPage: 128},
            });
            expect(isBrowserPageOpsWasmFailure(result)).toBe(true);
            expect(arrayBufferSpy).not.toHaveBeenCalled();
        } finally {
            vi.unstubAllGlobals();
        }
    });

    it('tracks every worker holding an inspectScanCleanupPdf session and fans out closeSession to all holders (S7)', async () => {
        interface ICapturedMessage {
            id?: number;
            type: string;
            payload?: Record<string, unknown>;
        }
        class FakeMultiHolderWorker {
            public static instances: FakeMultiHolderWorker[] = [];
            public readonly calls: ICapturedMessage[] = [];
            public terminated = false;
            private readonly messageHandlers = new Set<(event: MessageEvent) => void>();
            private readonly errorHandlers = new Set<(event: ErrorEvent) => void>();

            public constructor() {
                FakeMultiHolderWorker.instances.push(this);
            }

            public addEventListener(type: string, handler: EventListenerOrEventListenerObject | null) {
                if (typeof handler !== 'function') {
                    return;
                }
                if (type === 'message') {
                    this.messageHandlers.add(handler as (event: MessageEvent) => void);
                } else if (type === 'error') {
                    this.errorHandlers.add(handler as (event: ErrorEvent) => void);
                }
            }

            public removeEventListener(type: string, handler: EventListenerOrEventListenerObject | null) {
                if (typeof handler !== 'function') {
                    return;
                }
                if (type === 'message') {
                    this.messageHandlers.delete(handler as (event: MessageEvent) => void);
                } else if (type === 'error') {
                    this.errorHandlers.delete(handler as (event: ErrorEvent) => void);
                }
            }

            public postMessage(message: unknown) {
                const parsed = message as ICapturedMessage;
                if (typeof parsed.id === 'number') {
                    this.calls.push(parsed);
                }
            }

            public reply(id: number, type: string, data: unknown) {
                const event = {data: {id, type, ok: true, data}} as MessageEvent;
                this.messageHandlers.forEach((handler) => handler(event));
            }

            public crash(message: string) {
                const event = {error: new Error(message), message} as ErrorEvent;
                this.errorHandlers.forEach((handler) => handler(event));
            }

            public terminate() {
                this.terminated = true;
            }
        }

        const lifecycleListeners = new Map<string, Set<EventListener>>();
        const fakeWindow = {
            addEventListener: (type: string, listener: EventListener) => {
                let set = lifecycleListeners.get(type);
                if (!set) {
                    set = new Set();
                    lifecycleListeners.set(type, set);
                }
                set.add(listener);
            },
            removeEventListener: (type: string, listener: EventListener) => {
                lifecycleListeners.get(type)?.delete(listener);
            },
            dispatchEvent: (event: Event) => {
                lifecycleListeners.get(event.type)?.forEach((listener) => listener(event));
                return true;
            },
        };

        vi.stubGlobal('window', fakeWindow);
        vi.stubGlobal('Worker', FakeMultiHolderWorker);
        vi.stubGlobal('navigator', {
            hardwareConcurrency: 4,
            deviceMemory: 8,
            userAgent: 'Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/135.0.0.0 Safari/537.36',
        });

        try {
            const {runBrowserPageOpsWorkerRequest} = await import('@app/platform/browser-api/browserPageOpsWorkerClient');
            const blob = new Blob([new Uint8Array([0x25, 0x50, 0x44, 0x46])]);

            // 1. Window 1 runs on Worker A under sessionId 77.
            const window1Promise = runBrowserPageOpsWorkerRequest(
                'inspectScanCleanupPdf',
                {
                    source: blob,
                    data: new Uint8Array(0),
                    pages: [],
                    pageRange: {firstPage: 1, lastPage: 128},
                    sessionId: 77,
                },
                {dedicated: true, requireWorker: true},
            );
            await vi.waitFor(() => expect(FakeMultiHolderWorker.instances[0]?.calls).toHaveLength(1));
            const workerA = FakeMultiHolderWorker.instances[0]!;
            const window1Req = workerA.calls[0]!;
            expect(window1Req.payload?.sessionId).toBe(77);
            workerA.reply(window1Req.id!, 'inspectScanCleanupPdf', {pageCount: 130, pages: []});
            await window1Promise;

            // 2. An unrelated operation (no affinityKey) reuses the warm Worker A and occupies it.
            const unrelatedPromise = runBrowserPageOpsWorkerRequest('renderScanCleanupRaster', {
                source: blob,
                request: {pageNumber: 1, dpi: 72, renderBox: 'cropBox', maxPixels: 100_000},
            });
            unrelatedPromise.catch(() => undefined);
            await vi.waitFor(() => expect(workerA.calls).toHaveLength(2));
            const unrelatedReq = workerA.calls[1]!;
            expect(unrelatedReq.type).toBe('renderScanCleanupRaster');

            // 3. Window 2 spills over to Worker B while Worker A is occupied.
            const window2Promise = runBrowserPageOpsWorkerRequest(
                'inspectScanCleanupPdf',
                {
                    source: blob,
                    data: new Uint8Array(0),
                    pages: [],
                    pageRange: {firstPage: 129, lastPage: 130},
                    sessionId: 77,
                },
                {dedicated: true, requireWorker: true},
            );
            await vi.waitFor(() => expect(FakeMultiHolderWorker.instances[1]?.calls).toHaveLength(1));
            const workerB = FakeMultiHolderWorker.instances[1]!;
            const window2Req = workerB.calls[0]!;
            expect(window2Req.payload?.sessionId).toBe(77);
            workerB.reply(window2Req.id!, 'inspectScanCleanupPdf', {pageCount: 130, pages: []});
            await window2Promise;

            // 4. Closing session 77 in `finally` must close BOTH Worker B (idle first) and Worker A (once free).
            const closePromise = runBrowserPageOpsWorkerRequest(
                'inspectScanCleanupPdf',
                {
                    data: new Uint8Array(0),
                    pages: [],
                    closeSession: 77,
                },
                {dedicated: true, requireWorker: true},
            );
            await vi.waitFor(() => expect(workerB.calls).toHaveLength(2));
            const closeBReq = workerB.calls[1]!;
            expect(closeBReq.payload?.closeSession).toBe(77);
            workerB.reply(closeBReq.id!, 'inspectScanCleanupPdf', {pageCount: 0, pages: []});

            // Complete the unrelated op on Worker A -> closeSession must now dispatch to Worker A too.
            workerA.reply(unrelatedReq.id!, 'renderScanCleanupRaster', framedP6Pixel());
            await unrelatedPromise;

            await vi.waitFor(() => expect(workerA.calls).toHaveLength(3));
            const closeAReq = workerA.calls[2]!;
            expect(closeAReq.payload?.closeSession).toBe(77);
            workerA.reply(closeAReq.id!, 'inspectScanCleanupPdf', {pageCount: 0, pages: []});
            await closePromise;

            // 5. If a worker crashes while holding a session, it is removed from the holder set and not respawned on close.
            const s78Win1 = runBrowserPageOpsWorkerRequest(
                'inspectScanCleanupPdf',
                {
                    source: blob,
                    data: new Uint8Array(0),
                    pages: [],
                    pageRange: {firstPage: 1, lastPage: 10},
                    sessionId: 78,
                },
                {dedicated: true, requireWorker: true},
            );
            await vi.waitFor(() => expect(workerA.calls.length + workerB.calls.length).toBe(6));
            const firstHolder = workerA.calls.length === 4 ? workerA : workerB;
            const secondHolder = firstHolder === workerA ? workerB : workerA;
            const s78Req1 = firstHolder.calls.at(-1)!;
            firstHolder.reply(s78Req1.id!, 'inspectScanCleanupPdf', {pageCount: 20, pages: []});
            await s78Win1;

            const blocker = runBrowserPageOpsWorkerRequest('renderScanCleanupRaster', {
                source: blob,
                request: {pageNumber: 1, dpi: 72, renderBox: 'cropBox', maxPixels: 100_000},
            });
            blocker.catch(() => undefined);
            await vi.waitFor(() => expect(firstHolder.calls.at(-1)?.type).toBe('renderScanCleanupRaster'));

            const s78Win2 = runBrowserPageOpsWorkerRequest(
                'inspectScanCleanupPdf',
                {
                    source: blob,
                    data: new Uint8Array(0),
                    pages: [],
                    pageRange: {firstPage: 11, lastPage: 20},
                    sessionId: 78,
                },
                {dedicated: true, requireWorker: true},
            );
            await vi.waitFor(() => expect(secondHolder.calls.at(-1)?.payload?.sessionId).toBe(78));
            secondHolder.reply(secondHolder.calls.at(-1)!.id!, 'inspectScanCleanupPdf', {pageCount: 20, pages: []});
            await s78Win2;

            // Crash firstHolder while blocker is running; this terminates firstHolder and removes it from session 78's holders.
            firstHolder.crash('simulated worker crash');
            await expect(blocker).rejects.toThrow(/simulated worker crash/);
            expect(firstHolder.terminated).toBe(true);

            const workerCountBeforeClose = FakeMultiHolderWorker.instances.length;
            const close78Promise = runBrowserPageOpsWorkerRequest(
                'inspectScanCleanupPdf',
                {
                    data: new Uint8Array(0),
                    pages: [],
                    closeSession: 78,
                },
                {dedicated: true, requireWorker: true},
            );
            await vi.waitFor(() => expect(secondHolder.calls.at(-1)?.payload?.closeSession).toBe(78));
            secondHolder.reply(secondHolder.calls.at(-1)!.id!, 'inspectScanCleanupPdf', {pageCount: 0, pages: []});
            await close78Promise;
            expect(FakeMultiHolderWorker.instances).toHaveLength(workerCountBeforeClose);

            // 6. A raster that names a session records its worker as a holder, so the session's close reaches it.
            const render79 = runBrowserPageOpsWorkerRequest('renderScanCleanupRaster', {
                source: blob,
                sessionId: 79,
                request: {pageNumber: 1, dpi: 72, renderBox: 'cropBox', maxPixels: 100_000},
            });
            const lastCallOf79 = (worker: FakeMultiHolderWorker) =>
                worker.calls.at(-1)?.type === 'renderScanCleanupRaster' && worker.calls.at(-1)?.payload?.sessionId === 79;
            await vi.waitFor(() => expect(FakeMultiHolderWorker.instances.some(lastCallOf79)).toBe(true));
            const renderHolder = FakeMultiHolderWorker.instances.find(lastCallOf79)!;
            renderHolder.reply(renderHolder.calls.at(-1)!.id!, 'renderScanCleanupRaster', framedP6Pixel());
            await render79;
            const close79Promise = runBrowserPageOpsWorkerRequest(
                'inspectScanCleanupPdf',
                {data: new Uint8Array(0), pages: [], closeSession: 79},
                {dedicated: true, requireWorker: true},
            );
            await vi.waitFor(() => expect(renderHolder.calls.at(-1)?.payload?.closeSession).toBe(79));
            renderHolder.reply(renderHolder.calls.at(-1)!.id!, 'inspectScanCleanupPdf', {pageCount: 0, pages: []});
            await close79Promise;
        } finally {
            fakeWindow.dispatchEvent(new Event('pagehide'));
            vi.unstubAllGlobals();
        }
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
            },
        ],
        // JPEG samples come from the libjpeg-turbo the engine links, as Poppler's.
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
                object.dict.set(PDFName.of('DecodeParms'), pdfDocument.context.obj({ColorTransform: 1}));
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
        expect(rendered.report).toMatchObject({status: 'rendered', compatibility: 'near'});
    });

    it('fails a scan raster whose JPEG libjpeg rejects, and paints the next page with a fresh engine', async () => {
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

        // libjpeg's fatal error traps; the bridge reports a trap as the engine
        // running out and loads a fresh one.
        expect(failed).toMatchObject({
            status: 'failed',
            error: {code: 'too-large'},
        });
        if (isBrowserPageOpsWasmFailure(rendered)) {
            throw new Error(`raster failed: ${rendered.error.message}`);
        }
        expect(rendered.report).toMatchObject({status: 'rendered', compatibility: 'exact'});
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
        expect(rendered.report).toEqual({status: 'unsupported', unsupported: expect.any(String), reason: expect.any(String)});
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
            error: {code: 'needs-password'},
        });
    });

    it('parses reachable FreeText and Popup entries through the writer WASM operation', async () => {
        const data = new Uint8Array(await readFile(join(process.cwd(), 'tests/fixtures/electron/freetext-lifecycle-test.pdf')));
        const wasm = await loadWasmRunner();
        const result = await wasm.run('parseAnnotations', {source: new Blob([data])});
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
        const result = await wasm.run('parseAnnotations', {source: new Blob([data])});
        if (result === null || 'status' in result) {
            throw new Error('Expected annotation parse WASM output');
        }
        const [header, firstChunk] = new TextDecoder().decode(result.data).split('\n');
        const note = (JSON.parse(firstChunk!) as {entries: Array<Record<string, unknown>>}).entries[0]!;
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
        const insertionPdf = await createPdf({pageWidths: [500]});

        const wasm = await loadWasmRunner();
        const wasmDelete = await wasm.structure({kind: 'delete', pages: [2]}, [basePdf]);
        const wasmExtract = await wasm.structure({kind: 'extract', pages: [3, 1]}, [basePdf]);
        const wasmReorder = await wasm.structure({kind: 'reorder', pages: [3, 1, 2]}, [basePdf]);
        const wasmInsert = await wasm.structure({kind: 'insert', afterPage: 1}, [basePdf, insertionPdf]);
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
            mutations: {pageCropRemovals: [requirePageIndex(1)]},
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
        const insertionPdf = await createPdf({pageWidths: [500]});
        const wasm = await loadWasmRunner();
        const operations = [
            {
                result: await wasm.structure({kind: 'delete', pages: [2]}, [basePdf]),
                labels: ['1', 'II'],
                destinationPage: 2,
            },
            {
                result: await wasm.structure({kind: 'reorder', pages: [3, 1, 2]}, [basePdf]),
                labels: ['II', '1', 'I'],
                destinationPage: 1,
            },
            {
                result: await wasm.structure({kind: 'insert', afterPage: 1}, [basePdf, insertionPdf]),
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
        const secondPdf = await createPdf({pageWidths: [500]});
        const wasm = await loadWasmRunner();

        const catalogResult = await wasm.run('readCatalog', {source: new Blob([sourcePdf])});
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

        const conformanceResult = await wasm.run('conformance', {source: new Blob([sourcePdf])});
        expect(conformanceResult).toEqual({
            isSigned: false,
            isEncrypted: false,
            isTagged: false,
            hasAcroForm: false,
            hasXfa: false,
            needsRendering: false,
            pdfaLevel: null,
            pdfaMetadataReason: 'absent',
        });

        const xfaPdf = await PDFDocument.load(sourcePdf);
        xfaPdf.catalog.set(PDFName.of('NeedsRendering'), xfaPdf.context.register(xfaPdf.context.obj(true)));
        xfaPdf.catalog.set(PDFName.of('AcroForm'), xfaPdf.context.obj({Fields: [], XFA: PDFString.of('<xdp/>')}));
        expect(await wasm.run('conformance', {source: new Blob([new Uint8Array(await xfaPdf.save())])})).toMatchObject({
            hasAcroForm: true,
            hasXfa: true,
            needsRendering: true,
        });

        const mergedResult = await wasm.structure({kind: 'merge'}, [sourcePdf, secondPdf]);
        assertSuccessfulWasmMutation(mergedResult);
        expect(mergedResult.pageCount).toBe(4);
        const merged = await PDFDocument.load(mergedResult.data);
        const mergedCatalog = await wasm.run('readCatalog', {source: new Blob([mergedResult.data])});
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
                {pageIndex: 3},
            ],
        });
        expect(readOutlineDestination(merged).objectNumber).toBe(merged.getPage(2).ref.objectNumber);
        expect(sourcePdf).toEqual(sourceSnapshot);
    });

    it('merges more than 500 documents and reads catalogs of more than 500 pages, as desktop does', async () => {
        const wasm = await loadWasmRunner();
        const onePage = await createPdf({pageWidths: [200]});
        const mergedResult = await wasm.structure(
            {kind: 'merge'},
            Array.from({length: 600}, () => onePage.slice()),
        );
        assertSuccessfulWasmMutation(mergedResult);
        expect(mergedResult.pageCount).toBe(600);
        expect((await PDFDocument.load(mergedResult.data)).getPageCount()).toBe(600);
        await expect(wasm.run('readCatalog', {source: new Blob([mergedResult.data])})).resolves.toMatchObject({bookmarks: []});
        await expect(wasm.run('conformance', {source: new Blob([mergedResult.data])})).resolves.toMatchObject({isEncrypted: false});
    });

    it('reads more than 2,048 page-label ranges, as desktop does', async () => {
        const wasm = await loadWasmRunner();
        const pdfDocument = await PDFDocument.create();
        const nums = [];
        for (let pageIndex = 0; pageIndex < 3_000; pageIndex += 1) {
            pdfDocument.addPage([100, 100]);
            nums.push(
                PDFNumber.of(pageIndex),
                pdfDocument.context.obj({
                    S: PDFName.of(pageIndex % 2 === 0 ? 'D' : 'r'),
                    P: PDFString.of(`part-${pageIndex}-`),
                }),
            );
        }
        pdfDocument.catalog.set(PDFName.of('PageLabels'), pdfDocument.context.obj({Nums: pdfDocument.context.obj(nums)}));
        const catalog = await wasm.run('readCatalog', {source: new Blob([(await pdfDocument.save()).slice()])});
        if (catalog === null || 'status' in catalog || !catalog.pageLabels) {
            throw new Error('Expected the browser page-ops catalog to read the page labels');
        }
        expect(catalog.pageLabels).toHaveLength(3_000);
        expect(catalog.pageLabels[2_999]).toMatchObject({
            pageIndex: 2_999,
            style: 'r',
            prefix: 'part-2999-',
        });
    });

    it('preserves and offsets catalogs from every document in mergePages', async () => {
        const sourcePdf = await createMetadataPdf();
        const wasm = await loadWasmRunner();

        const mergedResult = await wasm.structure({kind: 'merge'}, [sourcePdf, sourcePdf]);
        assertSuccessfulWasmMutation(mergedResult);

        const mergedCatalog = await wasm.run('readCatalog', {source: new Blob([mergedResult.data])});
        if (mergedCatalog === null || 'status' in mergedCatalog) {
            throw new Error('Expected a successful browser page-ops catalog read');
        }
        expect(mergedCatalog.bookmarks).toHaveLength(2);
        expect(mergedCatalog.bookmarks?.map((bookmark) => bookmark.pageIndex)).toEqual([2, 5]);
        expect(mergedCatalog.pageLabels?.map((range) => range.pageIndex)).toEqual([0, 1, 3, 4]);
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
        const catalog = await wasm.run('readCatalog', {source: new Blob([data.slice()])});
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
                pdfDocument.context.obj({Dests: {Names: [PDFHexString.fromText('caf\u00e9'), [pages[2], PDFName.of('FitH'), null]]}}),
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
                pdfDocument.context.obj({Dests: {Names: [key, [pages[2], PDFName.of('FitH'), null]]}}),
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
        const reread = await (await loadWasmRunner()).run('readCatalog', {source: new Blob([saved])});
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

    it('fails closed when core receives non-integer runtime page fields', async () => {
        const basePdf = await createPdf({pageWidths: [200]});
        const core = await loadCoreWithWasm();

        await expect(core.getPageGeometryFromPdfBytes(basePdf, 1.5)).rejects.toThrow('Invalid page-op WASM integer field');
        expect(core.fetchMock).toHaveBeenCalledWith(`https://viewer.test${browserWasmPath('evb-pdf-page-ops.wasm')}`, {
            signal: expect.any(AbortSignal),
        });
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

    it('rejects unknown writer instruction fields instead of silently stripping them', () => {
        const cropRect = {
            x: 0,
            y: 0,
            width: 100,
            height: 120,
        };
        const output = {cropRect};
        const page = {
            sourcePageIndex: 0,
            rotationQuarterTurns: 0,
            outputs: [output],
        };
        const split = {pages: [page]};
        expect(v.parse(SPLIT_PAGES_INSTRUCTIONS_SCHEMA, split)).toEqual(split);
        const clipped = {
            pages: [
                {
                    ...page,
                    outputs: [
                        {
                            ...output,
                            sourceClipRect: cropRect,
                        },
                    ],
                },
            ],
        };
        expect(v.parse(SPLIT_PAGES_INSTRUCTIONS_SCHEMA, clipped)).toEqual(clipped);
        for (const instructions of [
            {
                ...split,
                unexpected: true,
            },
            {
                pages: [
                    {
                        ...page,
                        outputs: [
                            {
                                ...output,
                                sourceClipRect: {
                                    ...cropRect,
                                    unexpected: true,
                                },
                            },
                        ],
                    },
                ],
            },
            {
                pages: [
                    {
                        ...page,
                        unexpected: true,
                    },
                ],
            },
            {
                pages: [
                    {
                        ...page,
                        outputs: [
                            {
                                ...output,
                                unexpected: true,
                            },
                        ],
                    },
                ],
            },
            {
                pages: [
                    {
                        ...page,
                        outputs: [
                            {
                                cropRect: {
                                    ...cropRect,
                                    unexpected: true,
                                },
                            },
                        ],
                    },
                ],
            },
            {
                pages: [
                    {
                        ...page,
                        outputs: [
                            {
                                ...output,
                                contentTransform: {
                                    scale: 1,
                                    translateX: 0,
                                    translateY: 0,
                                    unexpected: true,
                                },
                            },
                        ],
                    },
                ],
            },
        ]) {
            expect(v.safeParse(SPLIT_PAGES_INSTRUCTIONS_SCHEMA, instructions).success).toBe(false);
        }
        const overlayPage = {
            sourcePageIndex: 0,
            outputPageIndex: 0,
            matrix: [1, 0, 0, 1, 0, 0],
        };
        for (const instructions of [
            {
                pages: [overlayPage],
                unexpected: true,
            },
            {
                pages: [
                    {
                        ...overlayPage,
                        unexpected: true,
                    },
                ],
            },
            {
                pages: [
                    {
                        ...overlayPage,
                        sourceRegion: {
                            rect: cropRect,
                            matrix: overlayPage.matrix,
                            unexpected: true,
                        },
                    },
                ],
            },
            {
                pages: [
                    {
                        ...overlayPage,
                        sourceRegion: {
                            rect: {
                                ...cropRect,
                                unexpected: true,
                            },
                            matrix: overlayPage.matrix,
                        },
                    },
                ],
            },
        ]) {
            expect(v.safeParse(OVERLAY_TEXT_INSTRUCTIONS_SCHEMA, instructions).success).toBe(false);
        }
        expect(
            v.safeParse(RECOMPRESS_IMAGES_INSTRUCTIONS_SCHEMA, {
                targetDpi: 150,
                quality: 80,
                maxByteRatio: 0.9,
                unexpected: true,
            }).success,
        ).toBe(false);
        for (const instructions of [
            {
                maxByteRatio: 0.9,
                pages: [],
                unexpected: true,
            },
            {
                maxByteRatio: 0.9,
                pages: [
                    {
                        pageNumber: 1,
                        replacement: 0,
                        replacementPageNumber: 1,
                        unexpected: true,
                    },
                ],
            },
        ]) {
            expect(v.safeParse(REPLACE_PAGE_IMAGES_INSTRUCTIONS_SCHEMA, instructions).success).toBe(false);
        }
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
        expect(split.report).toEqual({textOmittedSourcePages: []});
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
        expect(overlaid.report).toEqual({textOmittedSourcePages: []});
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
                    images: Array<{outcome: string; objectNumber: number; sourceBytes: number; recompressedBytes: number}>;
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
                XObject: {Scan: image.ref},
                Properties: {Hidden: layer},
            }),
        );
        source.catalog.set(
            PDFName.of('OCProperties'),
            source.context.obj({
                OCGs: [layer],
                D: {OFF: [layer]},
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
        ) as {length: number; data: Uint8Array; report: {pages: Array<{outcome: string}>}};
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
            report: {pages: Array<{outcome: string}>};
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
            error: {message: expect.stringContaining('does not carry')},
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
        const basePdf = await createPdf({pageWidths: [200]});
        const wasm = await loadWasmRunner();

        expect(await wasm.structure({kind: 'delete', pages: [1]}, [basePdf])).toMatchObject({
            status: 'failed',
            error: {message: 'deletePages: cannot delete every page'},
        });
    });

    it('reports why the WASM asset could not be loaded', async () => {
        vi.resetModules();
        vi.stubGlobal('location', {href: 'https://viewer.test/workspace'});
        vi.stubGlobal('WebAssembly', NativeWebAssembly);
        vi.stubGlobal(
            'fetch',
            vi.fn(async () => new Response(null, {status: 404})),
        );
        const {tryRunBrowserPageOpsWithWasm} = await import('@app/platform/browser-api/tryRunBrowserPageOpsWithWasm');
        const basePdf = await createPdf({pageWidths: [200]});

        await expect(
            tryRunBrowserPageOpsWithWasm('decrypt', {
                source: new Blob([basePdf]),
                password: '',
            }),
        ).resolves.toEqual({
            status: 'failed',
            error: {
                code: 'io',
                message: 'The browser page tool could not be loaded: WASM module request failed with status 404',
            },
        });
    });

    it('reports a module with an incompatible allocation ABI', async () => {
        vi.resetModules();
        vi.stubGlobal('location', {href: 'https://viewer.test/workspace'});
        vi.stubGlobal(
            'fetch',
            vi.fn(async () => new Response(new ArrayBuffer(8))),
        );
        const wasmMock = createFailingPageOpsWasmExports('unused');
        wasmMock.exports.evb_wasm_request_allocation_abi_version.mockReturnValue(0);
        vi.stubGlobal('WebAssembly', {
            Memory: NativeWebAssembly.Memory,
            instantiate: vi.fn(async () => ({instance: {exports: wasmMock.exports}})),
        });
        const {tryRunBrowserPageOpsWithWasm} = await import('@app/platform/browser-api/tryRunBrowserPageOpsWithWasm');
        const basePdf = await createPdf({pageWidths: [200]});

        await expect(
            tryRunBrowserPageOpsWithWasm('decrypt', {
                source: new Blob([basePdf]),
                password: '',
            }),
        ).resolves.toEqual({
            status: 'failed',
            error: {
                code: 'io',
                message: 'The browser page tool could not be loaded: The browser page tool does not match this version of the app',
            },
        });
        expect(wasmMock.exports.evb_pdf_page_ops_alloc).not.toHaveBeenCalled();
    });

    it('preserves native WASM error envelopes when a page operation falls back', async () => {
        vi.resetModules();
        vi.stubGlobal('location', {href: 'https://viewer.test/workspace'});
        vi.stubGlobal(
            'fetch',
            vi.fn(async () => new Response(new ArrayBuffer(8))),
        );
        const wasmMock = createFailingPageOpsWasmExports(
            JSON.stringify({
                code: 'corrupt-xref',
                message: 'page wasm failed',
            }),
        );
        vi.stubGlobal('WebAssembly', {
            Memory: NativeWebAssembly.Memory,
            instantiate: vi.fn(async () => ({instance: {exports: wasmMock.exports}})),
        });
        const {tryRunBrowserPageOpsWithWasm} = await import('@app/platform/browser-api/tryRunBrowserPageOpsWithWasm');
        const basePdf = await createPdf({pageWidths: [200]});

        await expect(
            tryRunBrowserPageOpsWithWasm('decrypt', {
                source: new Blob([basePdf]),
                password: '',
            }),
        ).resolves.toEqual({
            status: 'failed',
            error: {
                code: 'corrupt-xref',
                message: 'page wasm failed',
            },
        });

        expect(wasmMock.run).toHaveBeenCalledTimes(1);
        expect(wasmMock.free).toHaveBeenCalledTimes(1);
    });

    it('classifies allocation failure without touching linear memory', async () => {
        vi.resetModules();
        vi.stubGlobal('location', {href: 'https://viewer.test/workspace'});
        vi.stubGlobal(
            'fetch',
            vi.fn(async () => new Response(new ArrayBuffer(8))),
        );
        const wasmMock = createFailingPageOpsWasmExports('unused');
        wasmMock.exports.evb_pdf_page_ops_alloc.mockReturnValue(0);
        vi.stubGlobal('WebAssembly', {
            Memory: NativeWebAssembly.Memory,
            instantiate: vi.fn(async () => ({instance: {exports: wasmMock.exports}})),
        });
        const {tryRunBrowserPageOpsWithWasm} = await import('@app/platform/browser-api/tryRunBrowserPageOpsWithWasm');
        const basePdf = await createPdf({pageWidths: [200]});

        await expect(
            tryRunBrowserPageOpsWithWasm('decrypt', {
                source: new Blob([basePdf]),
                password: '',
            }),
        ).resolves.toMatchObject({
            status: 'failed',
            error: {code: 'too-large'},
        });
        expect(wasmMock.run).not.toHaveBeenCalled();
        expect(wasmMock.free).not.toHaveBeenCalled();
    });

    it('rejects an out-of-bounds allocation pointer and releases ABI ownership', async () => {
        vi.resetModules();
        vi.stubGlobal('location', {href: 'https://viewer.test/workspace'});
        vi.stubGlobal(
            'fetch',
            vi.fn(async () => new Response(new ArrayBuffer(8))),
        );
        const wasmMock = createFailingPageOpsWasmExports('unused');
        const probePointer = wasmMock.alloc(7);
        wasmMock.free(probePointer, 6);
        expect(wasmMock.alloc(1)).toBe(0);
        wasmMock.free(probePointer, 7);
        const reusedPointer = wasmMock.alloc(1);
        expect(reusedPointer).not.toBe(0);
        wasmMock.free(reusedPointer, 1);
        wasmMock.alloc.mockClear();
        wasmMock.free.mockClear();
        wasmMock.setNextAllocationPointer(65_520);
        vi.stubGlobal('WebAssembly', {
            Memory: NativeWebAssembly.Memory,
            instantiate: vi.fn(async () => ({instance: {exports: wasmMock.exports}})),
        });
        const {tryRunBrowserPageOpsWithWasm} = await import('@app/platform/browser-api/tryRunBrowserPageOpsWithWasm');
        const basePdf = await createPdf({pageWidths: [200]});

        await expect(
            tryRunBrowserPageOpsWithWasm('decrypt', {
                source: new Blob([basePdf]),
                password: '',
            }),
        ).resolves.toMatchObject({
            status: 'failed',
            error: {code: 'invalid-request'},
        });
        expect(wasmMock.run).not.toHaveBeenCalled();
        expect(wasmMock.free).toHaveBeenCalledOnce();

        await expect(
            tryRunBrowserPageOpsWithWasm('decrypt', {
                source: new Blob([basePdf]),
                password: '',
            }),
        ).resolves.toMatchObject({status: 'failed'});
        expect(wasmMock.run).toHaveBeenCalledOnce();
        expect(wasmMock.free).toHaveBeenCalledTimes(2);
    });

    it('rejects an out-of-bounds output span and frees the valid request allocation', async () => {
        vi.resetModules();
        vi.stubGlobal('location', {href: 'https://viewer.test/workspace'});
        vi.stubGlobal(
            'fetch',
            vi.fn(async () => new Response(new ArrayBuffer(8))),
        );
        const wasmMock = createFailingPageOpsWasmExports('unused');
        const probePointer = wasmMock.alloc(7);
        wasmMock.free(probePointer, 6);
        expect(wasmMock.alloc(1)).toBe(0);
        wasmMock.free(probePointer, 7);
        const reusedPointer = wasmMock.alloc(1);
        expect(reusedPointer).not.toBe(0);
        wasmMock.free(reusedPointer, 1);
        wasmMock.alloc.mockClear();
        wasmMock.free.mockClear();
        wasmMock.run.mockReturnValue(0);
        wasmMock.exports.evb_pdf_page_ops_output_ptr.mockReturnValue(65_520);
        wasmMock.exports.evb_pdf_page_ops_output_len.mockReturnValue(32);
        vi.stubGlobal('WebAssembly', {
            Memory: NativeWebAssembly.Memory,
            instantiate: vi.fn(async () => ({instance: {exports: wasmMock.exports}})),
        });
        const {tryRunBrowserPageOpsWithWasm} = await import('@app/platform/browser-api/tryRunBrowserPageOpsWithWasm');
        const basePdf = await createPdf({pageWidths: [200]});

        await expect(
            tryRunBrowserPageOpsWithWasm('decrypt', {
                source: new Blob([basePdf]),
                password: '',
            }),
        ).resolves.toMatchObject({
            status: 'failed',
            error: {code: 'invalid-request'},
        });
        expect(wasmMock.run).toHaveBeenCalledOnce();
        expect(wasmMock.free).toHaveBeenCalledOnce();

        await expect(
            tryRunBrowserPageOpsWithWasm('decrypt', {
                source: new Blob([basePdf]),
                password: '',
            }),
        ).resolves.toMatchObject({
            status: 'failed',
            error: {code: 'invalid-request'},
        });
        expect(wasmMock.run).toHaveBeenCalledTimes(2);
        expect(wasmMock.free).toHaveBeenCalledTimes(2);
    });

    it.each([
        'not-json',
        JSON.stringify({
            code: 'future-native-code',
            message: 'future failure',
        }),
    ])('falls back to native-failure for malformed or unknown WASM errors', async (encodedError) => {
        vi.resetModules();
        vi.stubGlobal('location', {href: 'https://viewer.test/workspace'});
        vi.stubGlobal(
            'fetch',
            vi.fn(async () => new Response(new ArrayBuffer(8))),
        );
        const wasmMock = createFailingPageOpsWasmExports(encodedError);
        vi.stubGlobal('WebAssembly', {
            Memory: NativeWebAssembly.Memory,
            instantiate: vi.fn(async () => ({instance: {exports: wasmMock.exports}})),
        });
        const {tryRunBrowserPageOpsWithWasm} = await import('@app/platform/browser-api/tryRunBrowserPageOpsWithWasm');
        const basePdf = await createPdf({pageWidths: [200]});

        await expect(
            tryRunBrowserPageOpsWithWasm('decrypt', {
                source: new Blob([basePdf]),
                password: '',
            }),
        ).resolves.toMatchObject({
            status: 'failed',
            error: {code: 'native-failure'},
        });
    });
    it.each(['success', 'native-error', 'throw', 'malformed-success'] as const)(
        'clears encoded password bytes before releasing WASM memory on %s',
        async (outcome) => {
            vi.resetModules();
            vi.stubGlobal('location', {href: 'https://viewer.test/workspace'});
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
                instantiate: vi.fn(async () => ({instance: {exports: wasm.exports}})),
            });
            const {tryRunBrowserPageOpsWithWasm} = await import('@app/platform/browser-api/tryRunBrowserPageOpsWithWasm');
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
                    : {status: 'failed'},
            );
            expect(encodedBefore).toEqual(passwordBytes);
            expect(encodedAtRelease).toEqual(new Uint8Array(passwordBytes.byteLength));
            expect(encodedJs).toEqual(new Uint8Array(passwordBytes.byteLength));
        },
    );

    it('reads exact page geometry table and single-page geometry by bounded range without touching stream payloads', async () => {
        const pdfDocument = await PDFDocument.create();
        const marker = new TextEncoder().encode('EVB_STREAM_PAYLOAD_MARKER_START');
        const filler = new Uint8Array(512 * 1024);
        filler.set(marker, 0);
        filler.fill(0x5a, marker.byteLength);
        const contentRef = pdfDocument.context.register(pdfDocument.context.stream(filler));
        const page1 = pdfDocument.addPage([612, 792]);
        page1.node.set(PDFName.of('Contents'), contentRef);
        const page2 = pdfDocument.addPage([500, 700]);
        page2.setCropBox(20, 30, 400, 600);
        page2.setRotation(degrees(90));
        page2.node.set(PDFName.of('UserUnit'), PDFNumber.of(2));
        page2.node.set(PDFName.of('Contents'), contentRef);
        const pdfBytes = new Uint8Array(await pdfDocument.save());

        let markerOffset = -1;
        for (let i = 0; i <= pdfBytes.byteLength - marker.byteLength; i += 1) {
            let match = true;
            for (let j = 0; j < marker.byteLength; j += 1) {
                if (pdfBytes[i + j] !== marker[j]) {
                    match = false;
                    break;
                }
            }
            if (match) {
                markerOffset = i;
                break;
            }
        }
        expect(markerOffset).toBeGreaterThan(0);
        // Leave headroom for the 64 KiB terminal-xref tail window and 64 KiB block alignment.
        const forbiddenStart = markerOffset + 64 * 1024;
        const forbiddenEnd = markerOffset + 384 * 1024;

        class GuardedSyncBlob extends Blob {
            public constructor(
                public readonly content: Uint8Array,
                public readonly startOffset = 0,
            ) {
                super([content as BlobPart]);
            }

            public override slice(start = 0, end = this.size) {
                const clampedStart = Math.max(0, Math.min(this.size, start));
                const clampedEnd = Math.max(clampedStart, Math.min(this.size, end));
                return new GuardedSyncBlob(this.content.subarray(clampedStart, clampedEnd), this.startOffset + clampedStart);
            }

            public override arrayBuffer(): Promise<ArrayBuffer> {
                throw new Error('Range-read page geometry must never call Blob.arrayBuffer()');
            }
        }

        const wasm = await loadWasmRunner();
        const slices: Array<{start: number; length: number}> = [];
        vi.stubGlobal(
            'FileReaderSync',
            class {
                public readAsArrayBuffer(blob: Blob) {
                    if (!(blob instanceof GuardedSyncBlob)) {
                        throw new TypeError('Expected GuardedSyncBlob slice');
                    }
                    const start = blob.startOffset;
                    const end = start + blob.size;
                    expect(end <= forbiddenStart || start >= forbiddenEnd).toBe(true);
                    slices.push({
                        start,
                        length: blob.size,
                    });
                    return blob.content.slice().buffer;
                }
            },
        );

        const table = await wasm.run('readPageSizes', {source: new GuardedSyncBlob(pdfBytes)});
        expect(table).toEqual({
            pageCount: 2,
            pages: [
                {
                    pageNumber: 1,
                    xPoints: 0,
                    yPoints: 0,
                    widthPoints: 612,
                    heightPoints: 792,
                    rotation: 0,
                    userUnit: 1,
                },
                {
                    pageNumber: 2,
                    xPoints: 20,
                    yPoints: 30,
                    widthPoints: 400,
                    heightPoints: 600,
                    rotation: 90,
                    userUnit: 2,
                },
            ],
        });
        expect(slices.length).toBeGreaterThan(0);
        expect(Math.max(...slices.map((slice) => slice.length))).toBeLessThanOrEqual(64 * 1024);
        expect(slices.reduce((sum, slice) => sum + slice.length, 0)).toBeLessThan(pdfBytes.byteLength / 2);

        slices.length = 0;
        const geometry = await wasm.run('getPageGeometry', {
            source: new GuardedSyncBlob(pdfBytes),
            pageNumber: 2,
        });
        expect(geometry).toEqual({
            userUnit: 2,
            mediaBox: {
                x: 0,
                y: 0,
                width: 500,
                height: 700,
            },
            cropBox: {
                x: 20,
                y: 30,
                width: 400,
                height: 600,
            },
            rotation: 90,
        });
        expect(slices.length).toBeGreaterThan(0);
        expect(slices.reduce((sum, slice) => sum + slice.length, 0)).toBeLessThan(pdfBytes.byteLength / 2);

        slices.length = 0;
        const cropStatuses = await wasm.run('readPageCropStatuses', {
            source: new GuardedSyncBlob(pdfBytes),
            pages: [1, 2],
        });
        expect(cropStatuses).toEqual({
            pages: [
                {pageNumber: 1, cropStatus: 'uncropped'},
                {pageNumber: 2, cropStatus: 'cropped'},
            ],
        });
        expect(slices.length).toBeGreaterThan(0);
        expect(slices.reduce((sum, slice) => sum + slice.length, 0)).toBeLessThan(pdfBytes.byteLength / 2);
    });

    it('refuses encrypted PDFs in readPageSizes without attempting decryption', async () => {
        const encrypted = await readPasswordProtectedPdf();
        const wasm = await loadWasmRunner();
        const result = await wasm.run('readPageSizes', {source: new Blob([encrypted])});
        expect(result).toMatchObject({
            status: 'failed',
            error: {code: 'encrypted'},
        });
    });

    it('rejects non-integer and NaN offsets in createSyncBlobSource.read', async () => {
        const {createSyncBlobSource} = await import('@app/platform/browser/pdfPageEngine');
        const readAsArrayBuffer = vi.fn(() => new ArrayBuffer(4));
        const source = createSyncBlobSource(new Blob([Uint8Array.of(1, 2, 3, 4)]), {readAsArrayBuffer});
        const into = new Uint8Array(2);
        expect(() => source.read(into, Number.NaN)).toThrow('cross-reference');
        expect(() => source.read(into, 1.5)).toThrow('cross-reference');
        expect(() => source.read(into, -1)).toThrow('cross-reference');
        expect(readAsArrayBuffer).not.toHaveBeenCalled();
    });

    it('chunks large direct reads in createSyncBlobSource to bounded 1 MiB slices', async () => {
        const {createSyncBlobSource} = await import('@app/platform/browser/pdfPageEngine');
        const totalBytes = 2_500_000;
        const backing = new Uint8Array(totalBytes);
        for (let index = 0; index < totalBytes; index += 4096) {
            backing[index] = (index / 4096) & 0xff;
        }
        backing[totalBytes - 1] = 0x5a;
        const sliceSizes: number[] = [];
        const fakeBlob = {
            size: totalBytes,
            slice(start = 0, end = totalBytes) {
                const slice = backing.subarray(start, end);
                sliceSizes.push(slice.byteLength);
                return {slice} as unknown as Blob;
            },
        } as unknown as Blob;
        const source = createSyncBlobSource(fakeBlob, {
            readAsArrayBuffer(blob) {
                const slice = (blob as unknown as {slice: Uint8Array}).slice;
                return new Uint8Array(slice).buffer;
            },
        });
        const into = new Uint8Array(totalBytes);
        source.read(into, 0);
        expect(Math.max(...sliceSizes)).toBeLessThanOrEqual(1024 * 1024);
        expect(sliceSizes).toEqual([1024 * 1024, 1024 * 1024, totalBytes - 2 * 1024 * 1024]);
        expect(into[0]).toBe(backing[0]);
        expect(into[1024 * 1024]).toBe(backing[1024 * 1024]);
        expect(into[totalBytes - 1]).toBe(0x5a);
    });

    it('judges appendAdmission and reuses a scan-cleanup session across range-backed raster renders', async () => {
        const pdf = new Uint8Array(await readFile(join(process.cwd(), 'tests/fixtures/optimize-typeset-photo.pdf')));
        const wasm = await loadWasmRunner();

        const verdict = await wasm.run('appendAdmission', {source: new Blob([pdf.slice()])});
        expect(verdict).toEqual({verdict: 'appendable', reason: null});

        const latin1 = Buffer.from(pdf).toString('latin1');
        const damaged = new Uint8Array(Buffer.from(`${latin1.slice(0, latin1.lastIndexOf('startxref'))}startxref\n9\n%%EOF\n`, 'latin1'));
        expect(await wasm.run('appendAdmission', {source: new Blob([damaged])})).toEqual({
            verdict: 'repairable',
            repairKind: 'xref',
            reason: expect.any(String),
        });

        stubFileReaderSync();
        const fixture = join(process.cwd(), 'native/scan-cleanup/tests/fixtures/source-raster/jpeg-rgb');
        const expected = new Uint8Array(await readFile(join(fixture, 'expected.ppm')));
        const source = rangeBlob(new Uint8Array(await readFile(join(fixture, 'input.pdf'))));
        const request = {pageNumber: 1, dpi: 72, renderBox: 'cropBox', maxPixels: 4_000_000} as const;
        const oneShot = await wasm.run('renderScanCleanupRaster', {source, request});
        const sessionFirst = await wasm.run('renderScanCleanupRaster', {source, sessionId: 11, request});
        const sessionSecond = await wasm.run('renderScanCleanupRaster', {source, sessionId: 11, request});

        expect(oneShot).toEqual({data: expected, report: renderedReportOf(expected)});
        expect(sessionFirst).toEqual(oneShot);
        expect(sessionSecond).toEqual(oneShot);
        expect(source.log.wholeReads).toBe(0);
    });

    it('renders a different equal-length revision under a session ID once its close has dropped the old parse', async () => {
        // Two revisions whose files differ only in their pixels: the engine knows a session by its source's
        // length, so an ID must be closed before any other revision may use it (and the browser never reuses one).
        const buildRevision = async (shade: number) => {
            const pdfDocument = await PDFDocument.create({updateMetadata: false});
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
            return new Uint8Array(await pdfDocument.save({useObjectStreams: false}));
        };
        const dark = await buildRevision(0x20);
        const light = await buildRevision(0xd0);
        expect(dark.byteLength).toBe(light.byteLength);
        expect(dark).not.toEqual(light);
        const wasm = await loadRangeWasmRunner();
        const engine = await import('@app/platform/browser/pdfPageEngine');
        const request = {pageNumber: 1, dpi: 72, renderBox: 'cropBox', maxPixels: 1_000_000} as const;
        const render = async (bytes: Uint8Array, sessionId?: number) => {
            const rendered = await wasm.run('renderScanCleanupRaster', {
                source: rangeBlob(bytes),
                ...(sessionId === undefined ? {} : {sessionId}),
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
        expect(isBrowserPageOpsWasmFailure(await engine.inspectScanCleanupPdfFile({closeSession: 21}))).toBe(false);
        expect(await render(light, 21)).toEqual(lightRaster);
        // A second revision under its own ID never meets the first's parse.
        expect(await render(dark, 22)).toEqual(darkRaster);
        expect(await render(light, 23)).toEqual(lightRaster);
    });

    it('rasterizes a scan page of a cold multi-GiB PDF by bounded range reads, never materializing it', async () => {
        const {BROWSER_PAGE_OPS_MAX_REQUEST_BYTES} = await import('@contracts/browserPageOpsLimits');
        // One 8x8 gray scan page whose objects sit past 3 GiB of whitespace, with a classic cross-reference table.
        const buildSparsePdf = (padding: number) => {
            const head = new TextEncoder().encode('%PDF-1.7\n%âãÏÓ\n');
            const pixels = Array.from({length: 64}, (_, index) => String.fromCharCode((index * 37) & 0xff)).join('');
            const content = 'q 72 0 0 72 0 0 cm /Im0 Do Q';
            const objects = [
                '<< /Type /Catalog /Pages 2 0 R >>',
                '<< /Type /Pages /Kids [3 0 R] /Count 1 >>',
                '<< /Type /Page /Parent 2 0 R /MediaBox [0 0 72 72] /Resources << /XObject << /Im0 5 0 R >> >> /Contents 4 0 R >>',
                `<< /Length ${String(content.length)} >>\nstream\n${content}\nendstream`,
                `<< /Type /XObject /Subtype /Image /Width 8 /Height 8 /ColorSpace /DeviceGray /BitsPerComponent 8 /Length 64 >>\nstream\n${pixels}\nendstream`,
            ];
            const base = head.byteLength + padding;
            let body = '';
            const offsets: number[] = [];
            objects.forEach((object, index) => {
                offsets.push(base + body.length);
                body += `${String(index + 1)} 0 obj\n${object}\nendobj\n`;
            });
            const xrefAt = base + body.length;
            body += `xref\n0 ${String(objects.length + 1)}\n0000000000 65535 f \n`;
            body += offsets.map((offset) => `${String(offset).padStart(10, '0')} 00000 n \n`).join('');
            body += `trailer\n<< /Size ${String(objects.length + 1)} /Root 1 0 R >>\nstartxref\n${String(xrefAt)}\n%%EOF\n`;
            const tail = Uint8Array.from(body, (character) => character.charCodeAt(0));
            const size = base + tail.byteLength;
            const readAt = (start: number, end: number) => {
                const out = new Uint8Array(end - start).fill(0x20);
                const headEnd = Math.min(end, head.byteLength);
                if (start < headEnd) {
                    out.set(head.subarray(start, headEnd), 0);
                }
                const tailStart = Math.max(start, base);
                if (tailStart < end) {
                    out.set(tail.subarray(tailStart - base, end - base), tailStart - start);
                }
                return out;
            };
            return {size, readAt};
        };
        const wasm = await loadRangeWasmRunner();
        const request = {pageNumber: 1, dpi: 72, renderBox: 'cropBox', maxPixels: 1_000_000} as const;
        const compact = buildSparsePdf(0);
        const expected = await wasm.run('renderScanCleanupRaster', {
            source: new RangeBlob(compact.size, compact.readAt),
            request,
        });
        const sparse = buildSparsePdf(3 * 1024 * 1024 * 1024);
        expect(sparse.size).toBeGreaterThan(BROWSER_PAGE_OPS_MAX_REQUEST_BYTES);
        const source = new RangeBlob(sparse.size, sparse.readAt);

        const rendered = await wasm.run('renderScanCleanupRaster', {source, request});

        if (isBrowserPageOpsWasmFailure(rendered) || isBrowserPageOpsWasmFailure(expected)) {
            throw new Error(`raster failed: ${JSON.stringify(isBrowserPageOpsWasmFailure(rendered) ? rendered : expected)}`);
        }
        expect(rendered.report).toMatchObject({status: 'rendered', compatibility: 'exact', width: 72, height: 72});
        expect(rendered).toEqual(expected);
        expect(source.log.wholeReads).toBe(0);
        const bytesRead = source.log.slices.reduce((total, slice) => total + slice.end - slice.start, 0);
        expect(bytesRead).toBeLessThan(8 * 1024 * 1024);
        expect(Math.max(...source.log.slices.map((slice) => slice.end - slice.start))).toBeLessThanOrEqual(1024 * 1024);
    });

    it('releases a WASM instance a range-backed raster left past the high-water mark', async () => {
        const fixture = join(process.cwd(), 'native/scan-cleanup/tests/fixtures/source-raster/jpeg-rgb');
        const source = rangeBlob(new Uint8Array(await readFile(join(fixture, 'input.pdf'))));
        const wasm = await loadRangeWasmRunner();
        const {loadPdfPageOpsWasm} = await import('@app/platform/browser/pdfPageEngine');
        const {wasmMemoryHighWaterBytes} = await import('@app/platform/browser/loadWasmWithDeadline');
        const request = {pageNumber: 1, dpi: 72, renderBox: 'cropBox', maxPixels: 4_000_000} as const;

        const first = await wasm.run('renderScanCleanupRaster', {source, sessionId: 31, request});
        expect(isBrowserPageOpsWasmFailure(first)).toBe(false);
        const toolBefore = await loadPdfPageOpsWasm();
        const highWater = wasmMemoryHighWaterBytes();
        const currentBytes = toolBefore.memory.buffer.byteLength;
        expect(currentBytes).toBeLessThanOrEqual(highWater);

        // Simulate a large page growing the heap past the high-water limit.
        toolBefore.memory.grow(Math.ceil((highWater - currentBytes) / 65_536) + 1);
        expect(toolBefore.memory.buffer.byteLength).toBeGreaterThan(highWater);

        // The session's parse goes with the instance; the next request parses the source again.
        const second = await wasm.run('renderScanCleanupRaster', {source, sessionId: 31, request});
        expect(second).toEqual(first);
        const toolAfter = await loadPdfPageOpsWasm();
        expect(toolAfter).not.toBe(toolBefore);
        expect(toolAfter.memory.buffer.byteLength).toBeLessThanOrEqual(highWater);
        expect(await wasm.run('renderScanCleanupRaster', {source, sessionId: 31, request})).toEqual(first);
    });

    it('rethrows a stale Blob read as NotReadableError and discards an oversized WASM instance', async () => {
        const scanPdf = new Uint8Array(
            await readFile(join(process.cwd(), 'native/scan-cleanup/tests/fixtures/source-raster/jpeg-rgb/input.pdf')),
        );
        const wasm = await loadWasmRunner();
        const {loadPdfPageOpsWasm} = await import('@app/platform/browser/pdfPageEngine');
        const {wasmMemoryHighWaterBytes} = await import('@app/platform/browser/loadWasmWithDeadline');
        const toolBefore = await loadPdfPageOpsWasm();
        const highWater = wasmMemoryHighWaterBytes();

        class ThrowingFileReaderSync {
            public readAsArrayBuffer() {
                const currentBytes = toolBefore.memory.buffer.byteLength;
                if (currentBytes <= highWater) {
                    toolBefore.memory.grow(Math.ceil((highWater - currentBytes) / 65_536) + 1);
                }
                throw new DOMException('The requested file could not be read.', 'NotReadableError');
            }
        }
        vi.stubGlobal('FileReaderSync', ThrowingFileReaderSync);
        try {
            await expect(wasm.run('appendAdmission', {source: new Blob([scanPdf])})).rejects.toMatchObject({name: 'NotReadableError'});
            const toolAfter = await loadPdfPageOpsWasm();
            expect(toolAfter).not.toBe(toolBefore);
            expect(toolAfter.memory.buffer.byteLength).toBeLessThanOrEqual(highWater);
            // A raster's stale Blob surfaces as itself, so its caller refreshes the Blob and asks again.
            await expect(
                wasm.run('renderScanCleanupRaster', {
                    source: rangeBlob(scanPdf),
                    sessionId: 41,
                    request: {pageNumber: 1, dpi: 72, renderBox: 'cropBox', maxPixels: 4_000_000},
                }),
            ).rejects.toMatchObject({name: 'NotReadableError'});
        } finally {
            vi.unstubAllGlobals();
        }
    });

    it('refuses a range-backed raster without FileReaderSync instead of reading the Blob whole', async () => {
        const wasm = await loadWasmRunner();
        vi.stubGlobal('FileReaderSync', undefined);
        const source = new RangeBlob(5 * 1024 * 1024 * 1024, () => {
            throw new Error('A refused raster reads nothing');
        });

        const result = await wasm.run('renderScanCleanupRaster', {
            source,
            request: {pageNumber: 1, dpi: 72, renderBox: 'cropBox', maxPixels: 4_000_000},
        });

        expect(result).toMatchObject({status: 'failed', error: {code: 'invalid-request'}});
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
        expect(await wasm.run('appendAdmission', {source: countOverBlob})).toEqual({
            verdict: 'repairable',
            repairKind: 'page-tree',
            reason: expect.stringContaining('root /Count'),
        });
        const repaired = await wasm.run('repairPageTree', {source: countOverBlob});
        expect(isBrowserPageOpsWasmFailure(repaired)).toBe(false);
        if (!isBrowserPageOpsWasmFailure(repaired)) {
            expect(repaired.pageCount).toBe(1);
            expect(repaired.data.byteLength).toBeGreaterThan(0);
            const composed = new Blob([countOverBlob, repaired.data as Uint8Array<ArrayBuffer>]);
            expect(await wasm.run('appendAdmission', {source: composed})).toEqual({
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
        expect(await wasm.run('appendAdmission', {source: soleFreeBlob})).toEqual({
            verdict: 'repairable',
            repairKind: 'page-tree',
            reason: expect.stringContaining('invalid or null'),
        });
        expect(await wasm.run('repairPageTree', {source: soleFreeBlob})).toEqual({
            status: 'failed',
            error: expect.objectContaining({code: 'no-pages'}),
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
        const reordered = await wasm1.structure({kind: 'reorder', pages: [2, 1]}, [sourceBytes]);
        assertSuccessfulWasmMutation(reordered);
        const [reordId0, reordId1] = readLastTrailerIds(reordered.data);
        expect(reordId0).toBe(srcId0);
        expect(reordId1).toMatch(/^[0-9a-f]{32}$/u);
        expect(reordId1).not.toBe('0'.repeat(32));
        expect(reordId1).not.toBe(srcId1);

        // Two extracts across fresh WASM module instances produce distinct non-zero 16-byte equal pairs.
        const ext1 = await wasm1.structure({kind: 'extract', pages: [1]}, [sourceBytes]);
        assertSuccessfulWasmMutation(ext1);
        const wasm2 = await loadWasmRunner();
        const ext2 = await wasm2.structure({kind: 'extract', pages: [1]}, [sourceBytes]);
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
        const {appendPdfMutationsToBytes} = await import('@app/platform/browser/pdfPageEngine');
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
                mutations: normalizePdfNativeMutationSet({pageRotations: [{pageIndex: requirePageIndex(0), angle: 90}]}, 'test'),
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
            const failed = await wasm2.structure({kind: 'extract', pages: [1]}, [sourceBytes]);
            expect(failed).toEqual({
                status: 'failed',
                error: expect.objectContaining({code: 'native-failure'}),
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
            Uint8Array.from({length: 2 * chunk + 17}, (_, index) => (index * 31) % 251),
        ]) {
            expect(await wasm.run('sha256SourceFile', {source: new Blob([bytes])})).toEqual({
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
