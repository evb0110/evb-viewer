import { readFile } from 'node:fs/promises';
import { pathToFileURL } from 'node:url';
import { createCanvas, ImageData } from '@napi-rs/canvas';
import { decode as decodePng } from 'fast-png';
import { PDFDocument, rgb } from 'pdf-lib';
import UTIF, { type IUtifFrame } from 'utif';
import { afterEach, expect, it, onTestFinished, vi } from 'vitest';
import { browserWasmPath } from '@app/platform/browser/browserWasmAssets';
import { discardPdfPageOpsWasm } from '@app/platform/browser/pdfPageEngine';
import * as djvuWorker from '@app/platform/browser-api/createDjvuWorkerFromPath';
import * as filePicker from '@app/platform/browser-api/browserFilePickerAdapter';
import * as pdfLoader from '@app/platform/browser-api/loadBrowserPdfDocument';
import * as tiffStage from '@app/platform/browser-api/browserTiffExportWorkerClient';
import {
    loadBrowserRasterIoWasmTool,
    BROWSER_RASTER_IO_WASM_PATH,
    registerReadyBrowserRasterIoWasmModule,
    resetBrowserRasterIoWasmForTests,
} from '@app/platform/browser-api/browserRasterIoWasm';
import { createBrowserImageExportCapability } from '@app/platform/browser-api/createBrowserImageExportCapability';
import { encodeBrowserDjvuPagePng } from '@app/platform/browser-api/encodeBrowserDjvuPagePng';
import { browserDocumentStore } from '@app/platform/browserDocumentStore';
import { requireDocumentRef } from '@contracts/documentRef';
import { requirePageNumber } from '@contracts/pageNumbers';
import { createDjvuLibreEngine, type TDjvuLibreModuleFactory } from '@djvu-core/djvuLibreEngine';
import * as tiffEncoding from '@pdf-core/tiffEncoding';
import { loadStagedWasmFixture, resolvePinnedWasmGlue } from '../stagedWasmFixture';
import { installBrowserWasmHostShim, SyncBlob } from './browserWasmHostShim';

// Run the browser worker's WASM adapter in this thread. The exporter still
// opens the real document, probes its source DPI and paints the selected pages.
vi.mock('@app/platform/browser-api/browserPageOpsWorkerClient', async () => {
    const { tryRunBrowserPageOpsWithWasm } = await import('@app/platform/browser-api/tryRunBrowserPageOpsWithWasm');
    return {
        runBrowserPageOpsWorkerRequest: (...[type, payload]: Parameters<typeof tryRunBrowserPageOpsWithWasm>) =>
            tryRunBrowserPageOpsWithWasm(type, payload),
    };
});

const PAGE_DPI = { x: 300, y: 300 };
const SOURCE = requireDocumentRef('browser://documents/raster-export-source.pdf');

function firstTag(frame: IUtifFrame, tag: string) {
    const values: unknown = Reflect.get(frame, tag);
    const first: unknown = Array.isArray(values) ? values[0] : undefined;
    return typeof first === 'number' ? first : null;
}

function readTiffDpi(frame: IUtifFrame) {
    return firstTag(frame, 't296') === 2 ? { x: firstTag(frame, 't282'), y: firstTag(frame, 't283') } : null;
}

async function openDjvu(fixture: string) {
    const { module } = loadStagedWasmFixture('public/wasm/evb-djvulibre.wasm');
    const { default: factory } = (await import(pathToFileURL(resolvePinnedWasmGlue('public/wasm/evb-djvulibre.mjs')).href)) as {
        default: TDjvuLibreModuleFactory;
    };
    const engine = createDjvuLibreEngine({ loadEngine: async () => ({ module, factory }) });
    const source = await engine.openDocument({ initBytes: await readFile(`tests/fixtures/djvu/sources/${fixture}`) });
    const { pageCount } = await source.getDocInfo();
    const sizes = await Promise.all(Array.from({ length: pageCount }, (_, index) => source.getPageInfo(index + 1)));
    // Skip worker transport. Decode the same source pixels and PNG with the shipping WASM engines.
    vi.spyOn(djvuWorker, 'createDjvuWorkerFromPath').mockResolvedValue({
        renderPage: source.renderPage,
        renderPagePng: (pageNumber) => encodeBrowserDjvuPagePng(source, loadBrowserRasterIoWasmTool, pageNumber),
        terminate() {},
    } as Awaited<ReturnType<typeof djvuWorker.createDjvuWorkerFromPath>>);
    vi.spyOn(djvuWorker, 'getDjvuWorkerPageSizes').mockResolvedValue(sizes);
    return () => {
        source.close();
        engine.dispose();
    };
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
    const source = new SyncBlob(await pdf.save());
    const browser = installBrowserWasmHostShim(() => '.', [browserWasmPath('evb-pdf-page-ops.wasm'), browserWasmPath('evb-pdf-tile.wasm')]);
    onTestFinished(() => {
        discardPdfPageOpsWasm();
        browser.dispose();
    });
    const open = pdfLoader.loadBrowserPdfDocument;
    vi.spyOn(pdfLoader, 'loadBrowserPdfDocument').mockImplementation((_, options) => open(source, options));
}

function captureExports() {
    const output: Buffer[] = [];
    vi.stubGlobal('document', { createElement: () => createCanvas(1, 1) });
    vi.stubGlobal('ImageData', ImageData);
    vi.stubGlobal('MessageChannel', undefined);
    vi.spyOn(browserDocumentStore, 'createStoredDocument').mockImplementation(async (name) =>
        requireDocumentRef(`browser://documents/${name}`),
    );
    vi.spyOn(browserDocumentStore, 'replaceWithHandleBackedDocument').mockResolvedValue(undefined);
    vi.spyOn(browserDocumentStore, 'touchRecentFile').mockResolvedValue(undefined);
    vi.spyOn(tiffStage, 'openBrowserTiffStageClient').mockResolvedValue(null);
    vi.spyOn(filePicker, 'openBrowserOutputSink').mockImplementation(async () => {
        const chunks: Uint8Array[] = [];
        return {
            write: async (chunk) => {
                chunks.push(chunk.slice());
            },
            close: async () => {
                output.push(Buffer.concat(chunks));
            },
            abort: async () => true,
        };
    });
    vi.spyOn(filePicker, 'writeBytesToHandle').mockImplementation(async (_handle, bytes) => {
        output.push(bytes instanceof Blob ? Buffer.from(await bytes.arrayBuffer()) : Buffer.from(bytes));
    });
    return output;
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
    resetBrowserRasterIoWasmForTests();
    vi.restoreAllMocks();
    vi.unstubAllGlobals();
});

it('writes exactly one DjVu PNG density chunk before image data at 300 DPI', async () => {
    const { module } = loadStagedWasmFixture('public/wasm/evb-raster-io.wasm');
    expect(registerReadyBrowserRasterIoWasmModule(BROWSER_RASTER_IO_WASM_PATH, module)).toBe(true);
    const dispose = await openDjvu('bitonal-faint-pencil.djvu');
    try {
        const output = captureExports();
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
    } finally {
        dispose();
    }
});

it.each(['pdf', 'djvu'] as const)('exports one Classic TIFF frame for %s under each TIFF suffix', async (kind) => {
    const output = captureExports();
    const dispose = kind === 'djvu' ? await openDjvu('bitonal-faint-pencil.djvu') : undefined;
    try {
        if (kind === 'pdf') {
            await stagePatternedPdf(1);
        }
        for (const fileName of ['page-001.tif', 'chosen.TIF', 'chosen.TIFF']) {
            chooseFile(fileName);
            await createBrowserImageExportCapability().exportPdfToImages(SOURCE, selectedPages(1), undefined, kind);
            const bytes = output.pop()!;
            expect(Array.from(bytes.subarray(0, 4))).toEqual([77, 77, 0, 42]);
            const frames = UTIF.decode(bytes);
            expect(frames).toHaveLength(1);
            expect(frames.map(readTiffDpi)).toEqual([PAGE_DPI]);
            UTIF.decodeImage(bytes, frames[0]!);
            expect(UTIF.toRGBA8(frames[0]!).byteLength).toBeGreaterThan(0);
        }
    } finally {
        dispose?.();
    }
});

it.each(['pdf', 'djvu'] as const)('streams all five %s pages with bounded strips, page order and density', async (kind) => {
    const output = captureExports();
    const dispose = kind === 'djvu' ? await openDjvu('browser-tiff-5-pages.djvu') : undefined;
    try {
        if (kind === 'pdf') {
            await stagePatternedPdf(5);
        }
        // Match the browser acceptance's two-page test boundary, using the real planner and writer.
        const split = tiffEncoding.splitTiffPageDescriptorsForClassicLimit;
        vi.spyOn(tiffEncoding, 'splitTiffPageDescriptorsForClassicLimit').mockImplementation((pages) =>
            split(pages, tiffEncoding.estimateMultiPageTiffByteLength(pages.slice(0, 2))),
        );
        await createBrowserImageExportCapability().exportPdfToMultiPageTiff(SOURCE, selectedPages(5), undefined, kind);
        expect(output.map((part) => UTIF.decode(part).length)).toEqual([2, 2, 1]);
        let pageNumber = 0;
        for (const part of output) {
            for (const frame of UTIF.decode(part)) {
                const offset = firstTag(frame, 't273')!;
                const length = firstTag(frame, 't279')!;
                expect(offset).toBeGreaterThan(8);
                expect(offset + length).toBeLessThanOrEqual(part.byteLength);
                expect(readTiffDpi(frame)).toEqual(PAGE_DPI);
                UTIF.decodeImage(part, frame);
                const rgba = UTIF.toRGBA8(frame);
                pageNumber += 1;
                if (kind === 'pdf') {
                    expect(Math.abs(rgba[0]! - Math.round(pageNumber * 25.5))).toBeLessThanOrEqual(1);
                }
            }
        }
    } finally {
        dispose?.();
    }
});

it('encodes the 1 by 2 inch PDF page into a 300 by 600 pixel TIFF at 300 DPI', async () => {
    const output = captureExports();
    await stagePatternedPdf(1);
    chooseFile('density.tif');
    await createBrowserImageExportCapability().exportPdfToImages(SOURCE, selectedPages(1), undefined, 'pdf');
    const [frame] = UTIF.decode(output[0]!);
    expect({ width: firstTag(frame!, 't256'), height: firstTag(frame!, 't257'), dpi: readTiffDpi(frame!) }).toEqual({
        width: 300,
        height: 600,
        dpi: PAGE_DPI,
    });
});
