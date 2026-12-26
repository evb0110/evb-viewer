import { spawnSync } from 'node:child_process';
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { decodePng, decodeTiff, type IDecodedTiffFrame } from '@scripts/lib/raster-io-codec.mjs';
import { PDFDocument, rgb } from 'pdf-lib';
import { afterAll, beforeAll, describe, expect, it } from 'vitest';
import { runEngine } from '@scripts/lib/runEngine';
import { resolveImageExportFormat } from '@pdf-core/imageExportFileName';
import { readTiffResolutionDpi } from '@pdf-core/tiffEncoding';

const REPO_ROOT = resolve(import.meta.dirname, '../../..');
const PAGE_DPI = { x: 300, y: 300 } as const;

function readTiffDpi(frame: IDecodedTiffFrame) {
    return frame.resolutionUnit === 2 ? { x: frame.xResolution ?? null, y: frame.yResolution ?? null } : null;
}

function readExternalTiffInfo(filePath: string): string | null {
    const probe = spawnSync('tiffinfo', ['-h'], { stdio: 'ignore' });
    if (probe.error !== undefined) {
        return null;
    }
    const result = spawnSync('tiffinfo', [filePath], { encoding: 'utf8' });
    expect(result.status, result.stderr + result.stdout).toBe(0);
    return result.stdout;
}

async function stagePatternedPdf(filePath: string, pageCount: number) {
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
    writeFileSync(filePath, await pdf.save({ useObjectStreams: false }));
}

function createUniformRgbaBuffer(width: number, height: number, rgba: readonly [number, number, number, number]): Uint8Array {
    const out = new Uint8Array(width * height * 4);
    for (let i = 0; i < width * height; i += 1) {
        out[i * 4] = rgba[0];
        out[i * 4 + 1] = rgba[1];
        out[i * 4 + 2] = rgba[2];
        out[i * 4 + 3] = rgba[3];
    }
    return out;
}

function readPngChunkTypes(png: Buffer): string[] {
    const types: string[] = [];
    for (let offset = 8; offset < png.length; offset += png.readUInt32BE(offset) + 12) {
        types.push(png.toString('ascii', offset + 4, offset + 8));
    }
    return types;
}

describe('desktop evb-engine raster export contract', () => {
    let workDir = '';
    let onePagePdf = '';
    let fivePagePdf = '';
    const onePageDjvu = resolve(REPO_ROOT, 'tests/fixtures/djvu/sources/bitonal-faint-pencil.djvu');
    const fivePageDjvu = resolve(REPO_ROOT, 'tests/fixtures/djvu/sources/browser-tiff-5-pages.djvu');

    beforeAll(async () => {
        workDir = mkdtempSync(join(tmpdir(), 'evb-desktop-raster-export-'));
        onePagePdf = join(workDir, 'patterned-1.pdf');
        fivePagePdf = join(workDir, 'patterned-5.pdf');
        await Promise.all([stagePatternedPdf(onePagePdf, 1), stagePatternedPdf(fivePagePdf, 5)]);
    });

    afterAll(async () => {
        if (workDir) {
            rmSync(workDir, { recursive: true, force: true });
        }
    });

    it('writes exactly one DjVu PNG density chunk before image data at 300 DPI', async () => {
        const target = join(workDir, 'djvu-density.png');
        const result = await runEngine(
            {
                kind: 'image-export',
                options: { source: 'djvu', format: 'png', pageNumbers: [1], desktop: true },
            },
            [onePageDjvu],
            { outputPath: target },
        );
        expect(result.output).toBe(target);
        expect(result.report.files).toHaveLength(1);

        const png = readFileSync(target);
        expect(Array.from(png.subarray(0, 8))).toEqual([137, 80, 78, 71, 13, 10, 26, 10]);
        const types = readPngChunkTypes(png);
        expect(types.filter((type) => type === 'pHYs')).toHaveLength(1);
        expect(types.indexOf('pHYs')).toBeLessThan(types.indexOf('IDAT'));

        const { resolution } = decodePng(png);
        expect(resolution?.unit).toBe(1);
        expect({
            x: Math.round(resolution!.x * 0.0254),
            y: Math.round(resolution!.y * 0.0254),
        }).toEqual(PAGE_DPI);
    });

    it.each(['pdf', 'djvu'] as const)('exports one Classic TIFF frame for %s under each TIFF suffix', async (kind) => {
        const source = kind === 'pdf' ? onePagePdf : onePageDjvu;
        const suffixDir = join(workDir, `suffix-${kind}`);
        mkdirSync(suffixDir, { recursive: true });

        for (const fileName of ['page-001.tif', 'chosen.TIF', 'chosen.TIFF']) {
            expect(resolveImageExportFormat(fileName)).toBe('tiff');
            const target = join(suffixDir, fileName);
            const result = await runEngine(
                {
                    kind: 'image-export',
                    options: { source: kind, format: 'tiff', pageNumbers: [1], desktop: true },
                },
                [source],
                { outputPath: target },
            );
            expect(result.output).toBe(target);
            expect(result.report.files).toHaveLength(1);

            const bytes = readFileSync(target);
            expect(Array.from(bytes.subarray(0, 4))).toEqual([77, 77, 0, 42]);
            const frames = decodeTiff(bytes);
            expect(frames).toHaveLength(1);
            // Colour stays Deflate RGB, a black and white page is Group 4 without a predictor.
            const { compression, predictor, samplesPerPixel, extraSamples } = frames[0]!;
            expect({ compression, predictor, samplesPerPixel, extraSamples }).toEqual(
                kind === 'pdf'
                    ? { compression: 8, predictor: 2, samplesPerPixel: 3, extraSamples: [] }
                    : { compression: 4, predictor: 0, samplesPerPixel: 1, extraSamples: [] },
            );
            expect(frames.map(readTiffDpi)).toEqual([PAGE_DPI]);
            expect(frames[0]!.rgba.byteLength).toBeGreaterThan(0);
            expect(readTiffResolutionDpi(bytes)).toEqual({ xDpi: 300, yDpi: 300 });
        }
    });

    it('keeps a 26-page TIFF together and uses the smallest exact samples for each page', async () => {
        const width = 17;
        const height = 193;
        const size = { width, height, dpiX: 300, dpiY: 300 };
        // The very last pixel can require a different sample layout than all earlier strips.
        const lastPixels = [
            [0, 0, 0, 255],
            [47, 47, 47, 255],
            [47, 46, 47, 255],
            [47, 47, 47, 73],
            [47, 46, 47, 73],
        ];
        const originals = lastPixels.map((last) => {
            const pixels = createUniformRgbaBuffer(width, height, [255, 255, 255, 255]);
            pixels.set(last, pixels.length - 4);
            return pixels;
        });
        const paths = originals.map((pixels, index) => {
            const path = join(workDir, `last-sample-${index}.rgba`);
            writeFileSync(path, pixels);
            return path;
        });
        const inputs = Array.from({ length: 26 }, (_, page) => paths[page % paths.length]!);
        const target = join(workDir, 'whole-book.tif');
        const result = await runEngine(
            { kind: 'image-export', options: { source: { rgba: inputs.map(() => size) }, format: 'multipage-tiff', desktop: true } },
            inputs,
            { outputPath: target },
        );
        expect(result.report.files).toHaveLength(1);
        const bytes = readFileSync(target);
        const frames = decodeTiff(bytes);
        expect(frames).toHaveLength(inputs.length);
        let directory = bytes.readUInt32BE(4);
        for (const [page, frame] of frames.entries()) {
            const count = bytes.readUInt16BE(directory);
            const entries = Array.from({ length: count }, (_, k) => directory + 2 + 12 * k);
            const bits = entries.find((at) => bytes.readUInt16BE(at) === 258)!;
            const samples = bytes.readUInt32BE(bits + 4);
            const at = samples <= 2 ? bits + 8 : bytes.readUInt32BE(bits + 8);
            expect(bytes.readUInt16BE(at)).toBe(page % paths.length === 0 ? 1 : 8);
            directory = bytes.readUInt32BE(directory + 2 + 12 * count);
            const i = page % paths.length;
            expect(frame.samplesPerPixel).toBe([1, 1, 3, 2, 4][i]);
            expect(frame.extraSamples).toEqual(i >= 3 ? [2] : []);
            expect(frame.compression).toBe(i === 0 ? 4 : 8);
            expect(frame.predictor).toBe(i === 0 ? 0 : 2);
            expect(Buffer.from(frame.rgba)).toEqual(Buffer.from(originals[i]!));
        }
    });

    it('keeps the ordinary TIFF page at full resolution and reports one reduced page', async () => {
        const book = await PDFDocument.create();
        book.addPage([72, 72]);
        book.addPage([10_000, 1]);
        const source = join(workDir, 'one-banner.pdf');
        writeFileSync(source, await book.save());
        const target = join(workDir, 'one-banner.tif');
        const result = await runEngine(
            { kind: 'image-export', options: { source: 'pdf', format: 'multipage-tiff', desktop: true } },
            [source],
            { outputPath: target },
        );
        const frames = decodeTiff(readFileSync(target));
        expect(frames.map(readTiffDpi)).toEqual([PAGE_DPI, { x: 235, y: 235 }]);
        expect(result.report.dpiClamped).toEqual({ requestedDpi: 300, usedDpi: 235, pageCount: 1 });
    });

    it('encodes a 1 by 2 inch PDF page into a 300 by 600 pixel TIFF at 300 DPI', async () => {
        const target = join(workDir, 'pdf-density.tif');
        const result = await runEngine(
            {
                kind: 'image-export',
                options: { source: 'pdf', format: 'tiff', pageNumbers: [1], desktop: true },
            },
            [onePagePdf],
            { outputPath: target },
        );
        expect(result.output).toBe(target);

        const [frame] = decodeTiff(readFileSync(target));
        expect({ width: frame!.width, height: frame!.height, dpi: readTiffDpi(frame!) }).toEqual({
            width: 300,
            height: 600,
            dpi: PAGE_DPI,
        });
        const tiffInfo = readExternalTiffInfo(target);
        if (tiffInfo) {
            expect(tiffInfo).toMatch(/Image Width:\s*300\s+Image Length:\s*600/u);
            expect(tiffInfo).toMatch(/Resolution:\s*300,\s*300\s+pixels\/inch/u);
        }
    });

    it.each(['pdf', 'djvu'] as const)(
        'streams all five %s pages with bounded strips, page order, density, and dynamic part splitting',
        async (kind) => {
            const source = kind === 'pdf' ? fivePagePdf : fivePageDjvu;
            const fullPath = join(workDir, `full-${kind}.tif`);
            const full = await runEngine(
                {
                    kind: 'image-export',
                    options: {
                        source: kind,
                        format: 'multipage-tiff',
                        pageNumbers: [1, 2, 3, 4, 5],
                        desktop: false,
                    },
                },
                [source],
                { outputPath: fullPath },
            );
            expect(full.output).toBe(fullPath);
            expect(full.report.files).toHaveLength(1);
            const fullBytes = readFileSync(fullPath);
            expect(decodeTiff(fullBytes)).toHaveLength(5);

            // Derive a two-page budget from the measured full size and verify multi-part splitting.
            const splitPath = join(workDir, `split-${kind}.bin`);
            const split = await runEngine(
                {
                    kind: 'image-export',
                    options: {
                        source: kind,
                        format: 'multipage-tiff',
                        pageNumbers: [1, 2, 3, 4, 5],
                        desktop: false,
                        maxPartBytes: Math.ceil(fullBytes.byteLength / 2),
                    },
                },
                [source],
                { outputPath: splitPath },
            );
            expect(split.output).toBe(splitPath);
            expect(split.report.files.map((file) => file.suffix)).toEqual(['-part-001', '-part-002', '-part-003']);

            const splitBuf = readFileSync(splitPath);
            const parts = split.report.files.map((file) => splitBuf.subarray(file.offset, file.offset + file.length));
            expect(parts.map((part) => decodeTiff(part).length)).toEqual([2, 2, 1]);

            let pageNumber = 0;
            for (const part of parts) {
                for (const frame of decodeTiff(part)) {
                    const offset = frame.stripOffsets[0]!;
                    const length = frame.stripByteCounts[0]!;
                    expect(offset).toBeGreaterThan(8);
                    expect(offset + length).toBeLessThanOrEqual(part.byteLength);
                    expect(readTiffDpi(frame)).toEqual(PAGE_DPI);
                    pageNumber += 1;
                    if (kind === 'pdf') {
                        expect(Math.abs(frame.rgba[0]! - Math.round(pageNumber * 25.5))).toBeLessThanOrEqual(1);
                    }
                }
            }

            // Desktop mode also produces a valid 5-page TIFF with sorted page numbers.
            const desktopPath = join(workDir, `desktop-book-${kind}.tiff`);
            const desktopRes = await runEngine(
                {
                    kind: 'image-export',
                    options: {
                        source: kind,
                        format: 'multipage-tiff',
                        pageNumbers: [5, 3, 1, 4, 2],
                        desktop: true,
                    },
                },
                [source],
                { outputPath: desktopPath },
            );
            expect(desktopRes.output).toBe(desktopPath);
            expect(desktopRes.report.files).toHaveLength(1);
            const desktopFrames = decodeTiff(readFileSync(desktopPath));
            expect(desktopFrames).toHaveLength(5);
            if (kind === 'pdf') {
                // Desktop mode sorts page numbers ascending (1..5).
                desktopFrames.forEach((frame, index) => {
                    expect(Math.abs(frame.rgba[0]! - Math.round((index + 1) * 25.5))).toBeLessThanOrEqual(1);
                });
            }
        },
    );

    it('preserves straight RGBA alpha in Deflate multi-page TIFF and encodes PNG, JPEG, and tiny 3x2 TIFF with exact dimensions and DPI', async () => {
        const alphaRaw = join(workDir, 'alpha-16x12.rgba');
        const opaqueRaw = join(workDir, 'opaque-12x16.rgba');
        const tiny3x2Raw = join(workDir, 'tiny-3x2.rgba');

        // Partially transparent saturated page: straight samples must survive Deflate TIFF unchanged.
        writeFileSync(alphaRaw, createUniformRgbaBuffer(16, 12, [255, 0, 128, 128]));
        writeFileSync(opaqueRaw, createUniformRgbaBuffer(12, 16, [20, 180, 90, 255]));
        // S8 regression: 3x2 colorful RGB(A) image -> single TIFF preserves exact 3x2 pixels.
        const tinyPixels = new Uint8Array([
            240, 10, 20, 255, 220, 45, 30, 255, 200, 80, 40, 255,
            180, 115, 50, 255, 160, 150, 60, 255, 140, 185, 70, 255,
        ]);
        writeFileSync(tiny3x2Raw, tinyPixels);

        const multiTiffOut = join(workDir, 'rgba-multi.tif');
        await runEngine(
            {
                kind: 'image-export',
                options: {
                    source: {
                        rgba: [
                            { width: 16, height: 12, dpiX: 300, dpiY: 300 },
                            { width: 12, height: 16, dpiX: 300, dpiY: 300 },
                        ],
                    },
                    format: 'multipage-tiff',
                    desktop: true,
                },
            },
            [alphaRaw, opaqueRaw],
            { outputPath: multiTiffOut },
        );
        const multiBytes = readFileSync(multiTiffOut);
        const ifds = decodeTiff(multiBytes);
        expect(ifds).toHaveLength(2);
        expect(ifds.map((ifd) => ifd.compression)).toEqual([8, 8]);
        expect(ifds.map((ifd) => ifd.predictor)).toEqual([2, 2]);
        expect(ifds.map((ifd) => ifd.samplesPerPixel)).toEqual([4, 3]);
        expect(ifds.map((ifd) => ifd.extraSamples)).toEqual([[2], []]);
        expect(readTiffResolutionDpi(multiBytes)).toEqual({ xDpi: 300, yDpi: 300 });
        expect(Array.from(ifds[0]!.rgba.slice(0, 4))).toEqual([255, 0, 128, 128]);
        expect(Array.from(ifds[1]!.rgba.slice(0, 4))).toEqual([20, 180, 90, 255]);

        const pngOut = join(workDir, 'rgba-single.png');
        await runEngine(
            {
                kind: 'image-export',
                options: {
                    source: { rgba: [{ width: 16, height: 12, dpiX: 300, dpiY: 300 }] },
                    format: 'png',
                    desktop: true,
                },
            },
            [alphaRaw],
            { outputPath: pngOut },
        );
        const pngBytes = readFileSync(pngOut);
        expect(Array.from(pngBytes.subarray(0, 8))).toEqual([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]);
        const pngChunks = readPngChunkTypes(pngBytes);
        expect(pngChunks.indexOf('pHYs')).toBeGreaterThan(-1);
        expect(pngChunks.indexOf('pHYs')).toBeLessThan(pngChunks.indexOf('IDAT'));
        const decodedPng = decodePng(pngBytes);
        expect({ width: decodedPng.width, height: decodedPng.height, channels: decodedPng.channels }).toEqual({
            width: 16,
            height: 12,
            channels: 4,
        });
        expect(Array.from(decodedPng.data.slice(0, 4))).toEqual([255, 0, 128, 128]);

        const jpgOut = join(workDir, 'rgba-single.jpg');
        await runEngine(
            {
                kind: 'image-export',
                options: {
                    source: { rgba: [{ width: 16, height: 12, dpiX: 240, dpiY: 240 }] },
                    format: 'jpeg',
                    desktop: true,
                },
            },
            [opaqueRaw],
            { outputPath: jpgOut },
        );
        const jpgBytes = readFileSync(jpgOut);
        expect(jpgBytes[0]).toBe(0xff);
        expect(jpgBytes[1]).toBe(0xd8);
        expect(jpgBytes.byteLength).toBeGreaterThan(20);

        const tinyTiffOut = join(workDir, 'tiny-3x2.tif');
        await runEngine(
            {
                kind: 'image-export',
                options: {
                    source: { rgba: [{ width: 3, height: 2, dpiX: 300, dpiY: 300 }] },
                    format: 'tiff',
                    desktop: true,
                },
            },
            [tiny3x2Raw],
            { outputPath: tinyTiffOut },
        );
        const [tinyIfd] = decodeTiff(readFileSync(tinyTiffOut));
        expect({ width: tinyIfd!.width, height: tinyIfd!.height, dpi: readTiffDpi(tinyIfd!) }).toEqual({
            width: 3,
            height: 2,
            dpi: PAGE_DPI,
        });
        expect(Array.from(tinyIfd!.rgba)).toEqual(Array.from(tinyPixels));
    });

    it('honors PDF CropBox dimensions and display annotation visibility policy in exported PNGs', async () => {
        const cropFixture = resolve(REPO_ROOT, 'tests/fixtures/pdf-raster/crop.pdf');
        const policyFixture = resolve(REPO_ROOT, 'tests/fixtures/pdf-raster/policy.pdf');

        const cropPngPath = join(workDir, 'crop-export.png');
        await runEngine(
            {
                kind: 'image-export',
                options: { source: 'pdf', format: 'png', pageNumbers: [1], desktop: true },
            },
            [cropFixture],
            { outputPath: cropPngPath },
        );
        const cropDecoded = decodePng(readFileSync(cropPngPath));
        // crop.pdf has MediaBox 96x80 pts and CropBox 64x60 pts; at 300 DPI the exported CropBox is 267x250 px.
        expect({ width: cropDecoded.width, height: cropDecoded.height }).toEqual({
            width: 267,
            height: 250,
        });

        const policyPngPath = join(workDir, 'policy-export.png');
        await runEngine(
            {
                kind: 'image-export',
                options: { source: 'pdf', format: 'png', pageNumbers: [1], desktop: true },
            },
            [policyFixture],
            { outputPath: policyPngPath },
        );
        const policyDecoded = decodePng(readFileSync(policyPngPath));
        expect({ width: policyDecoded.width, height: policyDecoded.height, channels: policyDecoded.channels }).toEqual({
            width: 417,
            height: 167,
            channels: 3,
        });
        // Hidden OCG, visible screen annotation, visible printable annotation, NoView annotation.
        for (const [x, expectedRgb] of [
            [40, [255, 255, 255]],
            [125, [255, 0, 0]],
            [225, [255, 0, 0]],
            [330, [255, 255, 255]],
        ] as const) {
            const offset = (125 * policyDecoded.width + x) * 3;
            expect(Array.from(policyDecoded.data.slice(offset, offset + 3)), `policy.pdf x=${x}`).toEqual([...expectedRgb]);
        }
    });
});
