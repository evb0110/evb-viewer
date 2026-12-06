import {browserWasmPath} from '@app/platform/browser/browserWasmAssets';
import {mkdir, mkdtemp, readFile, rm} from 'node:fs/promises';
import {createServer, type Server} from 'node:http';
import {join, resolve} from 'node:path';
import {inflateSync} from 'node:zlib';
import {build} from 'esbuild';
import {decode as decodePng} from 'fast-png';
import type {Page} from 'playwright';
import {afterAll, beforeAll, describe, expect, it} from 'vitest';
import {closeChromiumBrowser, connectOrLaunchChromium} from './browserIntegrationChromium';

const FIXTURES = resolve(process.cwd(), 'tests/fixtures/djvu/sources');
const PARITY_PAGES = [
    {fixture: 'photo-art.djvu', page: 1},
    {fixture: 'color-text-stamps-maps.djvu', page: 1},
    {fixture: 'layered.djvu', page: 1},
    {fixture: 'bitonal-faint-pencil.djvu', page: 1},
    // Page 2 is the 300 dpi page of this mixed-density document.
    {fixture: 'mixed-dpi.djvu', page: 2},
];
const PNG_FILTER_UP = 2;
// Chromium encodes a Canvas as 8-bit RGBA PNG even when every pixel is opaque.
const CANVAS_PNG_COLOR_TYPE = 6;

let server: Server;
let origin = '';
let temporaryDirectory = '';
let rasterIoAvailable = true;
let rasterIoRequests = 0;

interface IExportedPng {
    actionMs: number;
    bytesBase64: string;
}

interface IReferencePixels {
    width: number;
    height: number;
    dpi: number;
    nonOpaquePixels: number;
    rgbSha256: string;
}

beforeAll(async () => {
    await mkdir(join(process.cwd(), '.devkit'), {recursive: true});
    temporaryDirectory = await mkdtemp(join(process.cwd(), '.devkit/browser-djvu-png-export-'));
    const bundle = (entry: string, outfile: string) =>
        build({
            bundle: true,
            entryPoints: [resolve(process.cwd(), entry)],
            format: 'esm',
            outfile: join(temporaryDirectory, outfile),
            platform: 'browser',
            sourcemap: false,
            tsconfig: resolve(process.cwd(), 'tsconfig.json'),
        });
    await Promise.all([
        bundle('tests/integration/browser/browserDjvuPngExportAcceptanceEntry.ts', 'entry.js'),
        bundle('app/platform/browser-api/browserDjvuEngine.worker.ts', 'djvu-worker.js'),
    ]);
    const files = new Map<string, {path: string; type: string}>([
        ['/entry.js', {path: join(temporaryDirectory, 'entry.js'), type: 'text/javascript'}],
        ['/browserDjvuEngine.worker.ts', {path: join(temporaryDirectory, 'djvu-worker.js'), type: 'text/javascript'}],
        [browserWasmPath('evb-djvulibre.mjs'), {path: resolve(process.cwd(), 'public/wasm/evb-djvulibre.mjs'), type: 'text/javascript'}],
        [browserWasmPath('evb-djvulibre.wasm'), {path: resolve(process.cwd(), 'public/wasm/evb-djvulibre.wasm'), type: 'application/wasm'}],
        [browserWasmPath('evb-raster-io.wasm'), {path: resolve(process.cwd(), 'public/wasm/evb-raster-io.wasm'), type: 'application/wasm'}],
        ...PARITY_PAGES.map(
            ({fixture}) => [`/fixtures/${fixture}`, {path: join(FIXTURES, fixture), type: 'application/octet-stream'}] as const,
        ),
    ]);
    server = createServer((request, response) => {
        const pathname = new URL(request.url ?? '/', 'http://localhost').pathname;
        const file = files.get(pathname);
        if (!file) {
            response.writeHead(200, {'content-type': 'text/html'});
            response.end('<!doctype html><title>Browser DjVu PNG export acceptance</title><script type="module" src="/entry.js"></script>');
            return;
        }
        if (pathname === browserWasmPath('evb-raster-io.wasm')) {
            rasterIoRequests += 1;
            if (!rasterIoAvailable) {
                response.writeHead(404, {'cache-control': 'no-store'});
                response.end();
                return;
            }
        }
        void readFile(file.path).then((body) => {
            // Uncached, so each export's worker fetches and compiles its WASM again.
            response.writeHead(200, {'content-type': file.type, 'cache-control': 'no-store'});
            response.end(body);
        });
    });
    await new Promise<void>((resolveListen, rejectListen) => {
        server.once('error', rejectListen);
        server.listen(0, '127.0.0.1', resolveListen);
    });
    const address = server.address();
    if (!address || typeof address === 'string') {
        throw new Error('Browser DjVu PNG export acceptance harness did not bind a TCP port');
    }
    origin = `http://127.0.0.1:${address.port}`;
});

afterAll(async () => {
    if (server) {
        await new Promise<void>((resolveClose) => server.close(() => resolveClose()));
    }
    await rm(temporaryDirectory, {force: true, recursive: true});
});

async function openHarness(browser: Awaited<ReturnType<typeof connectOrLaunchChromium>>) {
    const page = await browser.newPage();
    await page.goto(origin);
    await page.waitForFunction(() => typeof Reflect.get(globalThis, '__evbExportDjvuPageAsPng') === 'function');
    return page;
}

function exportPng(page: Page, fixture: string, pageNumber: number) {
    return page.evaluate<IExportedPng, [string, number]>(
        ([path, number]) => Reflect.get(globalThis, '__evbExportDjvuPageAsPng')(path, number),
        [`/fixtures/${fixture}`, pageNumber],
    );
}

function readReference(page: Page, fixture: string, pageNumber: number) {
    return page.evaluate<IReferencePixels, [string, number]>(
        ([path, number]) => Reflect.get(globalThis, '__evbReadDjvuReferencePixels')(path, number),
        [`/fixtures/${fixture}`, pageNumber],
    );
}

async function exportWithRasterIo(page: Page, fixture: string, pageNumber: number, available: boolean) {
    rasterIoAvailable = available;
    const requestsBefore = rasterIoRequests;
    try {
        const exported = await exportPng(page, fixture, pageNumber);
        return {
            actionMs: exported.actionMs,
            bytes: Buffer.from(exported.bytesBase64, 'base64'),
            rasterIoRequests: rasterIoRequests - requestsBefore,
        };
    } finally {
        rasterIoAvailable = true;
    }
}

/** Walks the PNG chunk list and inflates the image data, independent of EVB code. */
function readPngStructure(bytes: Buffer) {
    const types: string[] = [];
    const idat: Buffer[] = [];
    let physical: {x: number; y: number; unit: number} | null = null;
    let width = 0;
    let height = 0;
    let colorType = -1;
    for (let offset = 8; offset < bytes.length;) {
        const length = bytes.readUInt32BE(offset);
        const type = bytes.toString('ascii', offset + 4, offset + 8);
        const data = bytes.subarray(offset + 8, offset + 8 + length);
        types.push(type);
        if (type === 'IHDR') {
            width = data.readUInt32BE(0);
            height = data.readUInt32BE(4);
            colorType = data[9]!;
        } else if (type === 'pHYs') {
            physical = {x: data.readUInt32BE(0), y: data.readUInt32BE(4), unit: data[8]!};
        } else if (type === 'IDAT') {
            idat.push(data);
        }
        offset += 12 + length;
    }
    const channels = colorType === 2 ? 3 : colorType === 6 ? 4 : 0;
    const raw = inflateSync(Buffer.concat(idat));
    const rowBytes = 1 + width * channels;
    const filters = new Set(Array.from({length: height}, (_, row) => raw[row * rowBytes]!));
    return {types, physical, colorType, filters};
}

function decodedRgb(bytes: Buffer) {
    const decoded = decodePng(bytes);
    const data = decoded.data as Uint8Array;
    if (decoded.depth !== 8 || (decoded.channels !== 3 && decoded.channels !== 4)) {
        throw new Error(`Unexpected PNG layout: ${decoded.channels} channels at depth ${decoded.depth}`);
    }
    if (decoded.channels === 3) {
        return {width: decoded.width, height: decoded.height, rgb: Buffer.from(data), alpha: null};
    }
    const pixels = decoded.width * decoded.height;
    const rgb = Buffer.alloc(pixels * 3);
    const alpha = Buffer.alloc(pixels);
    for (let pixel = 0; pixel < pixels; pixel += 1) {
        rgb[pixel * 3] = data[pixel * 4]!;
        rgb[pixel * 3 + 1] = data[pixel * 4 + 1]!;
        rgb[pixel * 3 + 2] = data[pixel * 4 + 2]!;
        alpha[pixel] = data[pixel * 4 + 3]!;
    }
    return {width: decoded.width, height: decoded.height, rgb, alpha};
}

function countDifferingPixels(left: Buffer, right: Buffer) {
    let differing = 0;
    for (let offset = 0; offset < left.length; offset += 3) {
        if (left[offset] !== right[offset] || left[offset + 1] !== right[offset + 1] || left[offset + 2] !== right[offset + 2]) {
            differing += 1;
        }
    }
    return differing;
}

async function sha256(bytes: Buffer) {
    const {createHash} = await import('node:crypto');
    return createHash('sha256').update(bytes).digest('hex');
}

function pixelsPerMetre(dpi: number) {
    return Math.max(1, Math.round(dpi / 0.0254));
}

/**
 * The main thread keeps the encoder a DjVu worker compiled and hands it to the
 * next one, so each lane runs in its own page: the Canvas page never has it.
 */
interface ILanePages {
    wasm: Page;
    canvas: Page;
}

async function openLanePages(browser: Awaited<ReturnType<typeof connectOrLaunchChromium>>): Promise<ILanePages> {
    return {
        wasm: await openHarness(browser),
        canvas: await openHarness(browser),
    };
}

async function expectRasterIoMatchesCanvas(pages: ILanePages, fixture: string, pageNumber: number) {
    const reference = await readReference(pages.wasm, fixture, pageNumber);
    const wasm = await exportWithRasterIo(pages.wasm, fixture, pageNumber, true);
    const canvas = await exportWithRasterIo(pages.canvas, fixture, pageNumber, false);
    const label = `${fixture} page ${pageNumber}`;

    // DjVuLibre renders opaque pages, so dropping alpha loses nothing.
    expect(reference.nonOpaquePixels, label).toBe(0);
    const wasmStructure = readPngStructure(wasm.bytes);
    const canvasStructure = readPngStructure(canvas.bytes);
    // The raster I/O encoder writes RGB with the Up filter on every row; the
    // fallback is the browser's own Canvas PNG.
    expect(wasmStructure.colorType, label).toBe(2);
    expect([...wasmStructure.filters], label).toEqual([PNG_FILTER_UP]);
    expect(canvas.rasterIoRequests, label).toBeGreaterThan(0);
    expect(canvasStructure.colorType, label).toBe(CANVAS_PNG_COLOR_TYPE);
    expect(canvas.bytes.equals(wasm.bytes), label).toBe(false);

    const wasmPixels = decodedRgb(wasm.bytes);
    const canvasPixels = decodedRgb(canvas.bytes);
    expect([wasmPixels.width, wasmPixels.height], label).toEqual([reference.width, reference.height]);
    expect([canvasPixels.width, canvasPixels.height], label).toEqual([reference.width, reference.height]);
    expect(canvasPixels.alpha?.every((value) => value === 255) ?? true, label).toBe(true);
    expect(countDifferingPixels(wasmPixels.rgb, canvasPixels.rgb), label).toBe(0);
    expect(await sha256(wasmPixels.rgb), label).toBe(reference.rgbSha256);

    for (const structure of [wasmStructure, canvasStructure]) {
        expect(
            structure.types.filter((type) => type === 'pHYs'),
            label,
        ).toHaveLength(1);
        expect(structure.types.indexOf('pHYs'), label).toBeLessThan(structure.types.indexOf('IDAT'));
        expect(structure.physical, label).toEqual({x: pixelsPerMetre(reference.dpi), y: pixelsPerMetre(reference.dpi), unit: 1});
    }
    return {reference, wasm, canvas};
}

describe('browser DjVu PNG export through raster I/O WASM in Chromium', () => {
    it('writes the same RGB pixels and density as Canvas PNG on real DjVu pages', async () => {
        const browser = await connectOrLaunchChromium();
        try {
            const pages = await openLanePages(browser);
            for (const {fixture, page: pageNumber} of PARITY_PAGES) {
                await expectRasterIoMatchesCanvas(pages, fixture, pageNumber);
            }
        } finally {
            await closeChromiumBrowser(browser);
        }
    });

    it('falls back to a valid Canvas PNG when the raster I/O WASM is unavailable', async () => {
        const browser = await connectOrLaunchChromium();
        try {
            const page = await openHarness(browser);
            const fallback = await exportWithRasterIo(page, 'photo-art.djvu', 1, false);
            const structure = readPngStructure(fallback.bytes);
            expect(fallback.rasterIoRequests).toBeGreaterThan(0);
            expect(structure.colorType).toBe(CANVAS_PNG_COLOR_TYPE);
            expect(decodedRgb(fallback.bytes)).toMatchObject({width: 640, height: 480});
            expect(structure.physical).toEqual({x: pixelsPerMetre(240), y: pixelsPerMetre(240), unit: 1});
        } finally {
            await closeChromiumBrowser(browser);
        }
    });
});
