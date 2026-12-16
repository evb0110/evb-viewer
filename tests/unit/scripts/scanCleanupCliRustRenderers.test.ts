import { mkdtemp, readdir, readFile, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { decodePng } from '@scripts/lib/raster-io-codec.mjs';
import { degrees, PDFDocument, PDFName, PDFNumber, rgb } from 'pdf-lib';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { readPngDimensions, readPpmDimensions } from '@evb/scan-cleanup/core/rasterLayerDimensions';
import * as pageOpsWasmRunner from '@node-runtime/pdfPageOpsWasmRunner';
import { CLI_RUST_RASTER_IDENTITY, createCliRustRenderers } from '@scripts/scanCleanupCliAdapters';

vi.mock('@node-runtime/pdfPageOpsWasmRunner', { spy: true });

const REPO_ROOT = resolve('.');
const DUMMY_PATHS = { pdftoppmBinary: 'pdf-raster-host' };
const noopLog = () => undefined;

const tempDirs: string[] = [];

async function makeTempDir(prefix: string): Promise<string> {
    const dir = await mkdtemp(join(tmpdir(), prefix));
    tempDirs.push(dir);
    return dir;
}

function parsePpmRgb(bytes: Buffer): { width: number; height: number; rgb: Uint8Array } {
    let newlines = 0;
    let offset = 0;
    while (offset < bytes.length && newlines < 3) {
        if (bytes[offset] === 0x0a) {
            newlines += 1;
        }
        offset += 1;
    }
    const headerTokens = bytes.subarray(0, offset).toString('ascii').trim().split(/\s+/u);
    expect(headerTokens[0]).toBe('P6');
    expect(headerTokens[3]).toBe('255');
    const width = Number(headerTokens[1]);
    const height = Number(headerTokens[2]);
    const rgbBytes = new Uint8Array(bytes.buffer, bytes.byteOffset + offset, bytes.byteLength - offset);
    expect(rgbBytes.byteLength).toBe(width * height * 3);
    return { width, height, rgb: rgbBytes };
}

function rgbAt(rgbBytes: Uint8Array, width: number, x: number, y: number): [number, number, number] {
    const idx = (y * width + x) * 3;
    return [rgbBytes[idx]!, rgbBytes[idx + 1]!, rgbBytes[idx + 2]!];
}

function pngRgbAt(decoded: ReturnType<typeof decodePng>, x: number, y: number): [number, number, number] {
    const idx = (y * decoded.width + x) * decoded.channels;
    return [decoded.data[idx]!, decoded.data[idx + 1]!, decoded.data[idx + 2]!];
}

afterEach(async () => {
    vi.clearAllMocks();
    await Promise.all(tempDirs.splice(0).map((dir) => rm(dir, { recursive: true, force: true })));
});

describe('CLI Rust PDF renderers (op54 + op55 tile)', () => {
    it('exports the Rust tile raster identity', () => {
        expect(CLI_RUST_RASTER_IDENTITY).toBe('cli-rust-tile-v1');
    });

    it('renders PNG and PPM with exact dimensions, white background, ROI crop, and no removeCrop derived view', async () => {
        const dir = await makeTempDir('evb-cli-rust-basic-');
        const pdfPath = join(dir, 'quadrants.pdf');
        const doc = await PDFDocument.create();
        const page = doc.addPage([100, 200]);
        // Top-left (PDF y: 100..200, x: 0..50): red; bottom-right (PDF y: 0..100, x: 50..100): blue.
        page.drawRectangle({ x: 0, y: 100, width: 50, height: 100, color: rgb(1, 0, 0) });
        page.drawRectangle({ x: 50, y: 0, width: 50, height: 100, color: rgb(0, 0, 1) });
        await writeFile(pdfPath, await doc.save());

        const renderers = createCliRustRenderers(REPO_ROOT);
        try {
            const ppmPath = join(dir, 'full.ppm');
            const pngPath = join(dir, 'full.png');
            const cropPath = join(dir, 'crop.ppm');

            await renderers.renderPagePpm(DUMMY_PATHS, noopLog, 1, pdfPath, ppmPath, 72);
            await renderers.renderPage(DUMMY_PATHS, noopLog, 1, pdfPath, pngPath, 72);
            await renderers.renderPagePpm(DUMMY_PATHS, noopLog, 1, pdfPath, cropPath, 72, undefined, undefined, {
                x: 40,
                y: 80,
                width: 30,
                height: 40,
            });

            expect(await readPpmDimensions(ppmPath)).toEqual({ width: 100, height: 200, isColor: true });
            expect(await readPngDimensions(pngPath)).toEqual({ width: 100, height: 200 });
            expect(await readPpmDimensions(cropPath)).toEqual({ width: 30, height: 40, isColor: true });

            const full = parsePpmRgb(await readFile(ppmPath));
            const crop = parsePpmRgb(await readFile(cropPath));
            const decodedPng = decodePng(await readFile(pngPath));

            // Top-left red, top-right white, bottom-left white, bottom-right blue.
            expect(rgbAt(full.rgb, full.width, 10, 10)).toEqual([255, 0, 0]);
            expect(rgbAt(full.rgb, full.width, 90, 10)).toEqual([255, 255, 255]);
            expect(rgbAt(full.rgb, full.width, 10, 190)).toEqual([255, 255, 255]);
            expect(rgbAt(full.rgb, full.width, 90, 190)).toEqual([0, 0, 255]);
            expect(pngRgbAt(decodedPng, 10, 10)).toEqual([255, 0, 0]);
            expect(pngRgbAt(decodedPng, 90, 190)).toEqual([0, 0, 255]);

            // ROI crop matches the exact translated pixel slice of the full PPM.
            for (let y = 0; y < crop.height; y += 1) {
                for (let x = 0; x < crop.width; x += 1) {
                    expect(rgbAt(crop.rgb, crop.width, x, y)).toEqual(rgbAt(full.rgb, full.width, 40 + x, 80 + y));
                }
            }

            const requestKinds = vi.mocked(pageOpsWasmRunner.executeDesktopPageOpsRequest).mock.calls.map(([, req]) => req.kind);
            expect(requestKinds).toContain('readViewerData');
            expect(requestKinds).toContain('decodePageImage');
            expect(requestKinds).not.toContain('removeCrop');

            const tileRequests = vi
                .mocked(pageOpsWasmRunner.executeDesktopPageOpsRequest)
                .mock.calls.filter(([, req]) => req.kind === 'decodePageImage')
                .map(([, req]) => (req as { request: unknown }).request);
            for (const req of tileRequests) {
                expect(req).toMatchObject({ box: 'view', intent: 'none', opaque: true });
            }

            // Atomic staging must leave no leftover *.tmp files in the output directory.
            const entries = await readdir(dir);
            expect(entries.filter((name) => name.endsWith('.tmp'))).toEqual([]);
        } finally {
            await renderers.dispose();
        }
    });

    it('renders box:"view" vs box:"media" directly via op55 without deriving a removeCrop PDF', async () => {
        const dir = await makeTempDir('evb-cli-rust-box-');
        const pdfPath = join(dir, 'cropped.pdf');
        const doc = await PDFDocument.create();
        const page = doc.addPage([120, 120]);
        // Outer green band in MediaBox (0..20), inner red square inside CropBox (20..100).
        page.drawRectangle({ x: 0, y: 0, width: 120, height: 120, color: rgb(0, 1, 0) });
        page.drawRectangle({ x: 20, y: 20, width: 80, height: 80, color: rgb(1, 0, 0) });
        page.setCropBox(20, 20, 80, 80);
        await writeFile(pdfPath, await doc.save());

        const renderers = createCliRustRenderers(REPO_ROOT);
        try {
            const viewPath = join(dir, 'view.ppm');
            const mediaPath = join(dir, 'media.ppm');
            await renderers.renderPagePpm(
                DUMMY_PATHS,
                noopLog,
                1,
                pdfPath,
                viewPath,
                72,
                undefined,
                undefined,
                undefined,
                undefined,
                'cropbox',
            );
            await renderers.renderPagePpm(
                DUMMY_PATHS,
                noopLog,
                1,
                pdfPath,
                mediaPath,
                72,
                undefined,
                undefined,
                undefined,
                undefined,
                'mediabox',
            );

            const viewImg = parsePpmRgb(await readFile(viewPath));
            const mediaImg = parsePpmRgb(await readFile(mediaPath));

            expect({ width: viewImg.width, height: viewImg.height }).toEqual({ width: 80, height: 80 });
            expect(rgbAt(viewImg.rgb, viewImg.width, 5, 5)).toEqual([255, 0, 0]);

            expect({ width: mediaImg.width, height: mediaImg.height }).toEqual({ width: 120, height: 120 });
            expect(rgbAt(mediaImg.rgb, mediaImg.width, 5, 5)).toEqual([0, 255, 0]);
            expect(rgbAt(mediaImg.rgb, mediaImg.width, 60, 60)).toEqual([255, 0, 0]);

            const calls = vi.mocked(pageOpsWasmRunner.executeDesktopPageOpsRequest).mock.calls;
            expect(calls.some(([, req]) => req.kind === 'removeCrop')).toBe(false);
            expect(calls.some(([, req]) => req.kind === 'decodePageImage' && 'box' in req.request && req.request.box === 'media')).toBe(
                true,
            );
            expect(calls.some(([, req]) => req.kind === 'decodePageImage' && 'box' in req.request && req.request.box === 'view')).toBe(
                true,
            );
        } finally {
            await renderers.dispose();
        }
    });

    it.each([
        { rotation: 0 as const, expectedDims: { width: 80, height: 120 }, redPoint: [10, 10] as const },
        { rotation: 90 as const, expectedDims: { width: 120, height: 80 }, redPoint: [110, 10] as const },
        { rotation: 180 as const, expectedDims: { width: 80, height: 120 }, redPoint: [70, 110] as const },
        { rotation: 270 as const, expectedDims: { width: 120, height: 80 }, redPoint: [10, 70] as const },
    ])('honors page rotation $rotation and non-zero MediaBox origin', async ({ rotation, expectedDims, redPoint }) => {
        const dir = await makeTempDir(`evb-cli-rust-rot-${String(rotation)}-`);
        const pdfPath = join(dir, 'rotated.pdf');
        const doc = await PDFDocument.create();
        const page = doc.addPage([80, 120]);
        page.setMediaBox(10, 20, 80, 120);
        // Unrotated top-left corner of MediaBox [10..90, 20..140]: x=[10..30], y=[120..140].
        page.drawRectangle({ x: 10, y: 120, width: 20, height: 20, color: rgb(1, 0, 0) });
        page.setRotation(degrees(rotation));
        await writeFile(pdfPath, await doc.save());

        const renderers = createCliRustRenderers(REPO_ROOT);
        try {
            const ppmPath = join(dir, 'out.ppm');
            await renderers.renderPagePpm(DUMMY_PATHS, noopLog, 1, pdfPath, ppmPath, 72);
            const img = parsePpmRgb(await readFile(ppmPath));
            expect({ width: img.width, height: img.height }).toEqual(expectedDims);
            expect(rgbAt(img.rgb, img.width, redPoint[0], redPoint[1])).toEqual([255, 0, 0]);
        } finally {
            await renderers.dispose();
        }
    });

    it('honors /UserUnit Poppler-scaled DPI and scaleToFitPx downscaling', async () => {
        const dir = await makeTempDir('evb-cli-rust-userunit-');
        const pdfPath = join(dir, 'userunit.pdf');
        const doc = await PDFDocument.create();
        const page = doc.addPage([100, 200]);
        page.node.set(PDFName.of('UserUnit'), PDFNumber.of(2));
        page.drawRectangle({ x: 0, y: 0, width: 100, height: 200, color: rgb(0, 0, 1) });
        await writeFile(pdfPath, await doc.save());

        const renderers = createCliRustRenderers(REPO_ROOT);
        try {
            // Poppler-scaled DPI 144 (= physical 72 * UserUnit 2) yields 200x400 px.
            const fullPath = join(dir, 'full.ppm');
            await renderers.renderPagePpm(DUMMY_PATHS, noopLog, 1, pdfPath, fullPath, 144);
            expect(await readPpmDimensions(fullPath)).toEqual({ width: 200, height: 400, isColor: true });

            const fitPath = join(dir, 'fit.ppm');
            await renderers.renderPagePpm(DUMMY_PATHS, noopLog, 1, pdfPath, fitPath, 144, undefined, undefined, undefined, {
                expectedWidthPx: 50,
                expectedHeightPx: 100,
                maxDimensionPx: 4000,
                maxPixels: 16_000_000,
                scaleToFitPx: 100,
            });
            expect(await readPpmDimensions(fitPath)).toEqual({ width: 50, height: 100, isColor: true });
        } finally {
            await renderers.dispose();
        }
    });

    it('uses intent:"none" when annotations are excluded and intent:"display" when included on annotated pages', async () => {
        const dir = await makeTempDir('evb-cli-rust-annots-');
        const pdfPath = join(dir, 'annotated.pdf');
        const doc = await PDFDocument.create();
        const page = doc.addPage([100, 100]);
        const apStream = doc.context.stream('0 0 1 rg 0 0 40 40 re f', {
            Type: PDFName.of('XObject'),
            Subtype: PDFName.of('Form'),
            BBox: [0, 0, 40, 40],
        });
        const apRef = doc.context.register(apStream);
        const annotRef = doc.context.register(
            doc.context.obj({
                Type: 'Annot',
                Subtype: 'Square',
                Rect: [30, 30, 70, 70],
                F: 4,
                AP: { N: apRef },
            }),
        );
        page.node.set(PDFName.of('Annots'), doc.context.obj([annotRef]));
        await writeFile(pdfPath, await doc.save());

        const renderers = createCliRustRenderers(REPO_ROOT);
        try {
            const excludedPath = join(dir, 'excluded.ppm');
            const includedPath = join(dir, 'included.ppm');
            await renderers.renderPagePpm(
                DUMMY_PATHS,
                noopLog,
                1,
                pdfPath,
                excludedPath,
                72,
                undefined,
                undefined,
                undefined,
                undefined,
                undefined,
                'exclude',
            );
            await renderers.renderPagePpm(
                DUMMY_PATHS,
                noopLog,
                1,
                pdfPath,
                includedPath,
                72,
                undefined,
                undefined,
                undefined,
                undefined,
                undefined,
                'include',
            );

            const excluded = parsePpmRgb(await readFile(excludedPath));
            const included = parsePpmRgb(await readFile(includedPath));
            expect(rgbAt(excluded.rgb, excluded.width, 50, 50)).toEqual([255, 255, 255]);
            expect(rgbAt(included.rgb, included.width, 50, 50)).toEqual([0, 0, 255]);

            const tileIntents = vi
                .mocked(pageOpsWasmRunner.executeDesktopPageOpsRequest)
                .mock.calls.flatMap(([, req]) => (req.kind === 'decodePageImage' && 'intent' in req.request ? [req.request.intent] : []));
            expect(tileIntents).toEqual(['none', 'display']);
        } finally {
            await renderers.dispose();
        }
    });

    it('rejects oversized limits, invalid crops, and pre-aborted signals without leaving files behind', async () => {
        const dir = await makeTempDir('evb-cli-rust-bounds-');
        const pdfPath = join(dir, 'small.pdf');
        const doc = await PDFDocument.create();
        doc.addPage([100, 100]);
        await writeFile(pdfPath, await doc.save());

        const renderers = createCliRustRenderers(REPO_ROOT);
        try {
            await expect(
                renderers.renderPagePpm(DUMMY_PATHS, noopLog, 1, pdfPath, join(dir, 'too-big.ppm'), 72, undefined, undefined, undefined, {
                    expectedWidthPx: 500,
                    expectedHeightPx: 500,
                    maxDimensionPx: 400,
                    maxPixels: 1_000_000,
                }),
            ).rejects.toThrow(RangeError);

            await expect(
                renderers.renderPagePpm(
                    DUMMY_PATHS,
                    noopLog,
                    1,
                    pdfPath,
                    join(dir, 'actual-too-big.ppm'),
                    72,
                    undefined,
                    undefined,
                    undefined,
                    {
                        expectedWidthPx: 50,
                        expectedHeightPx: 50,
                        maxDimensionPx: 80,
                        maxPixels: 100_000,
                    },
                ),
            ).rejects.toThrow(RangeError);

            await expect(
                renderers.renderPagePpm(DUMMY_PATHS, noopLog, 1, pdfPath, join(dir, 'bad-crop.ppm'), 72, undefined, undefined, {
                    x: -1,
                    y: 0,
                    width: 10,
                    height: 10,
                }),
            ).rejects.toThrow(TypeError);

            const aborted = new AbortController();
            aborted.abort(new DOMException('Canceled', 'AbortError'));
            await expect(
                renderers.renderPagePpm(DUMMY_PATHS, noopLog, 1, pdfPath, join(dir, 'aborted.ppm'), 72, undefined, aborted.signal),
            ).rejects.toMatchObject({ name: 'AbortError' });

            const remaining = await readdir(dir);
            expect(remaining).toEqual(['small.pdf']);
        } finally {
            await renderers.dispose();
        }
    });

    it('forwards layerPolicy:"pdf-default" to decodePageImage when configured', async () => {
        const dir = await makeTempDir('evb-cli-rust-layerpolicy-');
        const pdfPath = join(dir, 'layered.pdf');
        const doc = await PDFDocument.create();
        doc.addPage([16, 16]);
        await writeFile(pdfPath, await doc.save());

        const spy = vi.mocked(pageOpsWasmRunner.executeDesktopPageOpsRequest).mockImplementation((_runner, request) => {
            if (request.kind === 'decodePageImage' && !('resource' in request.request)) {
                return { pixels: new Uint8Array(request.request.width * request.request.height * 4).fill(255) } as never;
            }
            return {
                kind: 'page',
                pageNumber: 1,
                ref: { num: 1, gen: 0 },
                view: [0, 0, 16, 16],
                rotation: 0,
                userUnit: 1,
                hasAnnotations: false,
                hasStructure: false,
            } as never;
        });
        const renderers = createCliRustRenderers(REPO_ROOT, { layerPolicy: 'pdf-default' });
        try {
            const outPath = join(dir, 'layered.ppm');
            await renderers.renderPagePpm(DUMMY_PATHS, noopLog, 1, pdfPath, outPath, 72);
            expect(await readPpmDimensions(outPath)).toEqual({ width: 16, height: 16, isColor: true });
            const tileCall = spy.mock.calls.find(([, req]) => req.kind === 'decodePageImage');
            expect(tileCall?.[1]).toMatchObject({
                kind: 'decodePageImage',
                request: {
                    box: 'view',
                    intent: 'none',
                    layerPolicy: 'pdf-default',
                    opaque: true,
                },
            });
        } finally {
            spy.mockRestore();
            await renderers.dispose();
        }
    });
});
