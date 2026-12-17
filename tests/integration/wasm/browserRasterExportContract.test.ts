import { readFile } from 'node:fs/promises';
import { decodePng, decodeTiff, type IDecodedTiffFrame } from '@scripts/lib/raster-io-codec.mjs';
import { PDFDocument, rgb } from 'pdf-lib';
import { afterEach, beforeAll, expect, it, vi } from 'vitest';
import { browserWasmPath } from '@app/platform/browser/browserWasmAssets';
import * as filePicker from '@app/platform/browser-api/browserFilePickerAdapter';
import { createBrowserImageExportCapability } from '@app/platform/browser-api/createBrowserImageExportCapability';
import type { IEngineWorkerRequest, TEngineWorkerReply } from '@app/platform/browser-api/engine.worker';
import { browserDocumentStore } from '@app/platform/browserDocumentStore';
import { requireDocumentRevisionToken } from '@contracts/documentRevision';
import { requireDocumentRef } from '@contracts/documentRef';
import { requirePageNumber } from '@contracts/pageNumbers';
import { installBrowserWasmHostShim, SyncBlob } from './browserWasmHostShim';

// Run the production worker in-process. Its scratch Blobs, like its inputs,
// must be readable synchronously by FileReaderSync.
class WorkerBlob extends SyncBlob {
    constructor(parts: (SyncBlob | Uint8Array)[] = []) {
        super(Buffer.concat(parts.map((part) => (part instanceof SyncBlob ? part.rangeBytes : part))));
    }
}

let dispatch: (event: { data: IEngineWorkerRequest }) => void;
beforeAll(async () => {
    vi.stubGlobal('self', {
        addEventListener: (_name: string, listener: typeof dispatch) => {
            dispatch = listener;
        },
    });
    await import('@app/platform/browser-api/engine.worker');
    vi.unstubAllGlobals();
});

const PAGE_DPI = { x: 300, y: 300 };
const SOURCE = requireDocumentRef('browser://documents/raster-export-source.pdf');

function readTiffDpi(frame: IDecodedTiffFrame) {
    return frame.resolutionUnit === 2 ? { x: frame.xResolution ?? null, y: frame.yResolution ?? null } : null;
}

async function stagePatternedPdf(pageCount: number) {
    const pdf = await PDFDocument.create();
    for (let page = 0; page < pageCount; page += 1) {
        pdf.addPage([72, 144]).drawRectangle({
            x: 0,
            y: 0,
            width: 72,
            height: 144,
            color: rgb((page + 1) / 10, 0.2, 0.3),
        });
    }
    return pdf.save();
}

async function captureExports(kind: 'pdf' | 'djvu', pages: number) {
    const bytes =
        kind === 'pdf'
            ? await stagePatternedPdf(pages)
            : await readFile('tests/fixtures/djvu/sources/' + (pages === 1 ? 'bitonal-faint-pencil.djvu' : 'browser-tiff-5-pages.djvu'));
    installBrowserWasmHostShim(() => '.', [browserWasmPath('evb-engine.wasm')]);
    vi.stubGlobal('Blob', WorkerBlob);
    vi.stubGlobal(
        'Worker',
        class {
            onmessage!: (event: { data: TEngineWorkerReply }) => void;
            postMessage(data: IEngineWorkerRequest) {
                self.postMessage = (reply: TEngineWorkerReply) => this.onmessage({ data: reply });
                if (data.job.kind === 'image-export' && partLimit) {
                    data.job.options.maxPartBytes = partLimit;
                }
                dispatch({ data });
            }
            terminate() {}
        },
    );
    vi.spyOn(browserDocumentStore, 'readableRevision').mockResolvedValue({
        blob: new SyncBlob(bytes),
        token: requireDocumentRevisionToken('test'),
        instance: Symbol(),
        byteRevision: 1,
    });
    vi.spyOn(browserDocumentStore, 'assertDocumentRevisionCurrent').mockResolvedValue(undefined);
    const output: Buffer[] = [];
    let partLimit = 0;
    vi.spyOn(browserDocumentStore, 'createStoredDocument').mockImplementation(async (name) =>
        requireDocumentRef(`browser://documents/${name}`),
    );
    vi.spyOn(browserDocumentStore, 'replaceWithHandleBackedDocument').mockResolvedValue(undefined);
    vi.spyOn(browserDocumentStore, 'touchRecentFile').mockResolvedValue(undefined);
    function capture(blob: unknown) {
        if (!(blob instanceof SyncBlob)) {
            throw new Error('Expected an engine output range');
        }
        output.push(Buffer.from(blob.rangeBytes));
    }
    vi.spyOn(filePicker, 'writeBytesToHandle').mockImplementation(async (_handle, blob) => capture(blob));
    vi.spyOn(filePicker, 'downloadBrowserBytes').mockImplementation(async (blob) => capture(blob));
    return {
        output,
        limit: (bytes: number) => {
            partLimit = bytes;
        },
    };
}

function chooseFile(fileName: string) {
    vi.spyOn(filePicker, 'pickSaveTarget').mockResolvedValue({
        canceled: false,
        fileName,
        handle: { name: fileName } as FileSystemFileHandle,
    });
}

function selectedPages(count: number) {
    return Array.from({ length: count }, (_, index) => requirePageNumber(index + 1));
}

afterEach(() => {
    vi.restoreAllMocks();
    vi.unstubAllGlobals();
});

it('writes exactly one DjVu PNG density chunk before image data at 300 DPI', async () => {
    const { output } = await captureExports('djvu', 1);
    chooseFile('density.png');
    await createBrowserImageExportCapability().exportPdfToImages(SOURCE, selectedPages(1), undefined, 'djvu');
    const [png] = output;
    expect(Array.from(png!.subarray(0, 4))).toEqual([137, 80, 78, 71]);
    const types: string[] = [];
    for (let offset = 8; offset < png!.length; offset += png!.readUInt32BE(offset) + 12) {
        types.push(png!.toString('ascii', offset + 4, offset + 8));
    }
    expect(types.filter((type) => type === 'pHYs')).toHaveLength(1);
    expect(types.indexOf('pHYs')).toBeLessThan(types.indexOf('IDAT'));
    const { resolution } = decodePng(png!);
    expect(resolution?.unit).toBe(1);
    expect({ x: Math.round(resolution!.x * 0.0254), y: Math.round(resolution!.y * 0.0254) }).toEqual(PAGE_DPI);
});

it.each(['pdf', 'djvu'] as const)('exports one Classic TIFF frame for %s under each TIFF suffix', async (kind) => {
    const { output } = await captureExports(kind, 1);
    for (const fileName of ['page-001.tif', 'chosen.TIF', 'chosen.TIFF']) {
        chooseFile(fileName);
        await createBrowserImageExportCapability().exportPdfToImages(SOURCE, selectedPages(1), undefined, kind);
        const bytes = output.pop()!;
        expect(Array.from(bytes.subarray(0, 4))).toEqual([77, 77, 0, 42]);
        const frames = decodeTiff(bytes);
        expect(frames).toHaveLength(1);
        expect(frames.map(readTiffDpi)).toEqual([PAGE_DPI]);
        expect(frames[0]!.rgba.byteLength).toBeGreaterThan(0);
    }
});

it.each(['pdf', 'djvu'] as const)('streams all five %s pages with bounded strips, page order and density', async (kind) => {
    const { output, limit } = await captureExports(kind, 5);
    const capability = createBrowserImageExportCapability();
    // Derive a two-page budget from the measured size of this fixture.
    await capability.exportPdfToMultiPageTiff(SOURCE, selectedPages(5), undefined, kind);
    const book = output.pop()!;
    expect(decodeTiff(book)).toHaveLength(5);
    limit(Math.ceil(book.length / 2));
    await createBrowserImageExportCapability().exportPdfToMultiPageTiff(SOURCE, selectedPages(5), undefined, kind);
    expect(output.map((part) => decodeTiff(part).length)).toEqual([2, 2, 1]);
    let pageNumber = 0;
    for (const part of output) {
        for (const frame of decodeTiff(part)) {
            const offset = frame.stripOffsets[0]!;
            const length = frame.stripByteCounts[0]!;
            expect(offset).toBeGreaterThan(8);
            expect(offset + length).toBeLessThanOrEqual(part.byteLength);
            expect(readTiffDpi(frame)).toEqual(PAGE_DPI);
            const rgba = frame.rgba;
            pageNumber += 1;
            if (kind === 'pdf') {
                expect(Math.abs(rgba[0]! - Math.round(pageNumber * 25.5))).toBeLessThanOrEqual(1);
            }
        }
    }
});

it('encodes the 1 by 2 inch PDF page into a 300 by 600 pixel TIFF at 300 DPI', async () => {
    const { output } = await captureExports('pdf', 1);
    chooseFile('density.tif');
    await createBrowserImageExportCapability().exportPdfToImages(SOURCE, selectedPages(1), undefined, 'pdf');
    const [frame] = decodeTiff(output[0]!);
    expect({ width: frame!.width, height: frame!.height, dpi: readTiffDpi(frame!) }).toEqual({
        width: 300,
        height: 600,
        dpi: PAGE_DPI,
    });
});
