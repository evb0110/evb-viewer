import {mkdtemp, readdir, readFile, rm, writeFile} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {join} from 'node:path';
import {encode as encodePng} from 'fast-png';
import {afterEach, beforeEach, describe, expect, it} from 'vitest';
import {decodeOcrStructuredPageLayer} from '@contracts/ocrStructuredPageLayer';
import {runProductionOcrQualityCase} from '@electron/features/ocr/pipeline/runProductionOcrQualityCase';
import type {IOcrEngineRequest, IOcrEngineResult} from '@ocr-core/tesseractEngine';
import {tesseractHocr, tesseractHocrLine} from '@tests/helpers/tesseractHocr';

const WIDTH = 400;
const HEIGHT = 120;

describe('runProductionOcrQualityCase', () => {
    let root: string;
    let inputPath: string;

    beforeEach(async () => {
        root = await mkdtemp(join(tmpdir(), 'evb-ocr-quality-case-'));
        inputPath = join(root, 'page.pgm');
        // A white page, as a blank control renders.
        await writeFile(inputPath, Buffer.concat([Buffer.from(`P5\n${WIDTH} ${HEIGHT}\n255\n`), Buffer.alloc(WIDTH * HEIGHT, 255)]));
    });

    afterEach(async () => {
        await rm(root, {recursive: true, force: true});
    });

    const run = (hocr: string | Error, onRequest?: (request: IOcrEngineRequest) => void) =>
        runProductionOcrQualityCase({
            dpi: 300,
            inputPath,
            language: 'eng',
            outputDirectory: join(root, 'out'),
            recognitionOptions: {},
            tessdataDirectory: root,
            runEngine: async (request): Promise<IOcrEngineResult> => {
                onRequest?.(request);
                if (hocr instanceof Error) {
                    throw hocr;
                }
                return {passes: [{stderr: '', outputs: [new TextEncoder().encode(hocr)]}]};
            },
        });

    it('reports a page read without words without writing a layer over it', async () => {
        const result = await run(tesseractHocr(WIDTH, HEIGHT, []));
        expect(result).toMatchObject({
            layerPath: null,
            text: '',
            wordCount: 0,
            words: [],
            imageWidth: WIDTH,
            imageHeight: HEIGHT,
        });
        expect(result.diagnostics.map((diagnostic) => diagnostic.code)).toContain('OCR_NO_TEXT_RECOGNIZED');
        expect(await readdir(join(root, 'out'))).not.toContain('quality-ocr.layer.json');
    });

    it('writes the layer of a page read with words', async () => {
        const result = await run(tesseractHocrLine(WIDTH, HEIGHT, ['Quality', 'page']));
        expect(result).toMatchObject({text: 'Quality page', wordCount: 2, imageWidth: WIDTH, imageHeight: HEIGHT});
        const layer = decodeOcrStructuredPageLayer(await readFile(result.layerPath!));
        expect(layer?.blocks[0]?.lines[0]?.words.map((word) => word.text)).toEqual(['Quality', 'page']);
    });

    it('hands production OCR a PNG corpus page as the same pixels in PNM', async () => {
        const pixels = new Uint8Array(WIDTH * HEIGHT * 3).fill(255);
        pixels.set([10, 20, 30]);
        inputPath = join(root, 'page.png');
        await writeFile(inputPath, encodePng({width: WIDTH, height: HEIGHT, data: pixels, channels: 3, depth: 8}));
        const images: Uint8Array[] = [];
        const result = await run(tesseractHocrLine(WIDTH, HEIGHT, ['Quality']), (request) => images.push(request.image));
        expect(result).toMatchObject({text: 'Quality', imageWidth: WIDTH, imageHeight: HEIGHT});
        const header = Buffer.from(`P6\n${WIDTH} ${HEIGHT}\n255\n`);
        expect(images.length).toBeGreaterThan(0);
        expect(Buffer.from(images[0]!)).toEqual(Buffer.concat([header, pixels]));
    });

    it('expands a grayscale PNG corpus page to RGB PPM so Scan Cleanup preprocessing accepts it', async () => {
        const gray = new Uint8Array(WIDTH * HEIGHT).fill(255);
        gray[0] = 42;
        inputPath = join(root, 'page-gray.png');
        await writeFile(inputPath, encodePng({width: WIDTH, height: HEIGHT, data: gray, channels: 1, depth: 8}));
        const images: Uint8Array[] = [];
        const result = await run(tesseractHocrLine(WIDTH, HEIGHT, ['Gray']), (request) => images.push(request.image));
        expect(result).toMatchObject({text: 'Gray', imageWidth: WIDTH, imageHeight: HEIGHT});
        const header = Buffer.from(`P6\n${WIDTH} ${HEIGHT}\n255\n`);
        const expectedRgb = new Uint8Array(WIDTH * HEIGHT * 3).fill(255);
        expectedRgb.set([42, 42, 42]);
        expect(images.length).toBeGreaterThan(0);
        expect(Buffer.from(images[0]!)).toEqual(Buffer.concat([header, expectedRgb]));
    });

    it('fails a page recognition could not read', async () => {
        await expect(run(new Error('engine crashed'))).rejects.toThrow('engine crashed');
    });
});
