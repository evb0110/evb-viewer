import { mkdir, readFile, writeFile } from 'node:fs/promises';
import { join } from 'node:path';
import { decodePngWithWasm } from '@node-runtime/rasterIoWasm';
import type { IOcrSearchablePdfOptions } from '@contracts/electronApiOcr';
import { requirePageNumber } from '@contracts/pageNumbers';
import { getOcrScanCleanupMode } from '@contracts/scan-cleanup/ocrPreprocessing';
import { encodeOcrStructuredPageLayer } from '@contracts/ocrStructuredPageLayer';
import { ocrPageLayerText, ocrPageLayerWords } from '@ocr-core/ocrPageLayer';
import { encodePnm } from '@ocr-core/ppmRaster';
import { recognizeOcrPages, type IOcrRecognizedPage } from '@ocr-core/recognizeOcrPages';
import type { IOcrEngineRequest, IOcrEngineResult } from '@ocr-core/tesseractEngine';
import { prepareOcrPageRaster } from '@electron/features/ocr/pipeline/tryPreprocessOcrImage';

export interface IOcrProductionQualityCase {
    dpi: number;
    inputPath: string;
    language: string;
    outputDirectory: string;
    recognitionOptions: IOcrSearchablePdfOptions;
    tessdataDirectory: string;
    runEngine: (request: IOcrEngineRequest, signal: AbortSignal) => Promise<IOcrEngineResult>;
}

/**
 * The corpus renders its pages as PNG; production OCR reads only the PNM
 * Poppler writes, so a PNG page becomes the same pixels as RGB PPM here
 * (expanding 1-channel grayscale so Scan Cleanup preprocessing also accepts it).
 */
async function writeQualityCasePnm(inputPath: string, outputDirectory: string) {
    const bytes = await readFile(inputPath);
    if (bytes[0] === 0x50) {
        return inputPath;
    }
    const png = await decodePngWithWasm(bytes);
    if (png.depth !== 8 || (png.channels !== 1 && png.channels !== 3)) {
        throw new Error(`OCR quality page is an unsupported ${png.depth}-bit, ${png.channels}-channel PNG`);
    }
    let rgb: Uint8Array;
    if (png.channels === 3) {
        rgb = png.data as Uint8Array;
    } else {
        const gray = png.data as Uint8Array;
        rgb = new Uint8Array(gray.length * 3);
        for (let index = 0; index < gray.length; index += 1) {
            const value = gray[index]!;
            const offset = index * 3;
            rgb[offset] = value;
            rgb[offset + 1] = value;
            rgb[offset + 2] = value;
        }
    }
    const pnmPath = join(outputDirectory, 'quality-input.ppm');
    await writeFile(pnmPath, encodePnm(png.width, png.height, 3, rgb));
    return pnmPath;
}

/**
 * Quality-corpus adapter for the production OCR path: the shared page job on
 * an already-rendered page, so Poppler rasterization is the only production
 * stage outside this gate. Preprocessing follows the recognition options, as
 * in the app. The caller owns the returned layerPath, the page's serialized
 * layer for the text-layer writer; the corpus runner removes it with the
 * per-run output directory. A page read without words, such as a blank
 * control, has no layerPath: as in the app, nothing is written over the page,
 * and the corpus measures the page as it was.
 */
export async function runProductionOcrQualityCase(testCase: IOcrProductionQualityCase) {
    const signal = new AbortController().signal;
    const logMessages: string[] = [];
    const cleanupMode =
        testCase.recognitionOptions.preprocessingMode === undefined
            ? undefined
            : getOcrScanCleanupMode(testCase.recognitionOptions.preprocessingMode);
    await mkdir(testCase.outputDirectory, { recursive: true });
    const renderedPath = await writeQualityCasePnm(testCase.inputPath, testCase.outputDirectory);
    let recognized: IOcrRecognizedPage | undefined;
    let raster: { width: number; height: number } | undefined;
    const result = await recognizeOcrPages({
        pages: [
            {
                pageNumber: requirePageNumber(1),
                languages: testCase.language.split('+'),
            },
        ],
        extractionDpi: testCase.dpi,
        sourceDpiByPage: new Map(),
        options: testCase.recognitionOptions,
        lanes: 1,
        signal,
        renderPage: async (pageNumber, dpi) => {
            const prepared = await prepareOcrPageRaster({
                renderedPath,
                pageNumber,
                dpi,
                cleanupMode,
                log: (level, message) => logMessages.push(`${level}: ${message}`),
                signal,
            });
            raster = { width: prepared.width, height: prepared.height };
            return prepared;
        },
        runEngine: testCase.runEngine,
        prepareEarlyPrintModels: async () => {},
        readModel: (code) => readFile(join(testCase.tessdataDirectory, `${code}.traineddata`)),
        acceptPage: async (page) => {
            recognized = page;
        },
    });
    const readWithoutWords =
        !recognized &&
        result.errors.items.length === 0 &&
        result.diagnostics.items.some((diagnostic) => diagnostic.code === 'OCR_NO_TEXT_RECOGNIZED');
    if (!raster || (!recognized && !readWithoutWords)) {
        throw new Error(result.errors.items.join('; ') || 'Production OCR returned no page');
    }
    const diagnostics = recognized?.diagnostics ?? result.diagnostics.items;
    let layerPath: string | null = null;
    if (recognized) {
        layerPath = join(testCase.outputDirectory, 'quality-ocr.layer.json');
        await writeFile(layerPath, encodeOcrStructuredPageLayer(recognized.layer));
    }
    const words = (recognized ? ocrPageLayerWords(recognized.layer) : []).map((word) => ({
        text: word.text,
        x: word.bbox[0],
        y: word.bbox[1],
        width: word.bbox[2] - word.bbox[0],
        height: word.bbox[3] - word.bbox[1],
    }));
    return {
        diagnostics,
        logMessages,
        layerPath,
        preprocessing:
            testCase.recognitionOptions.preprocessingMode !== 'clean'
                ? 'off'
                : diagnostics.some((diagnostic) => diagnostic.code.startsWith('OCR_PREPROCESSING'))
                  ? 'raw-fallback'
                  : 'clean-applied',
        text: recognized ? ocrPageLayerText(recognized.layer) : '',
        wordCount: words.length,
        words,
        imageWidth: raster.width,
        imageHeight: raster.height,
    };
}
