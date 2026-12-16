import { createHash } from 'node:crypto';
import { readFile } from 'node:fs/promises';
import { pathToFileURL } from 'node:url';
import { decodePng as decode } from '@scripts/lib/raster-io-codec.mjs';
import { expect, it } from 'vitest';
import { OCR_LANGUAGE_MODEL_BYTES, OCR_LANGUAGE_MODEL_SHA256 } from '@contracts/ocrLanguages';
import { readHocrPages } from '@ocr-core/hocrReading';
import { encodePnm } from '@ocr-core/ppmRaster';
import { createTesseractEngine, type IOcrEngineResult, type TTesseractModuleFactory } from '@ocr-core/tesseractEngine';
import { createTesseractPassPlan } from '@ocr-core/tesseractRecipe';
import { loadStagedWasmFixture, resolvePinnedWasmGlue } from '../stagedWasmFixture';

const modelPath = 'resources/tesseract/tessdata/eng.traineddata';

function words(result: IOcrEngineResult) {
    const hocr = new TextDecoder().decode(result.passes[0]!.outputs[0]);
    return readHocrPages(hocr).flatMap((page) =>
        page.blocks.flatMap((block) =>
            block.paragraphs.flatMap((paragraph) => paragraph.lines.flatMap((line) => line.words.map(({ text, box }) => ({ text, box })))),
        ),
    );
}

it('recognizes the same word and box through file and byte model transport and recovers after decoder and model read faults', async () => {
    const { module } = loadStagedWasmFixture('public/wasm/evb-tesseract.wasm');
    const glue = resolvePinnedWasmGlue('public/wasm/evb-tesseract.mjs');
    const { default: factory } = (await import(pathToFileURL(glue).href)) as { default: TTesseractModuleFactory };
    const png = decode(await readFile('native/scan-cleanup/tests/fixtures/rescue/luther-p5-wahrscheinlich-line.png'));
    expect([png.channels, png.depth]).toEqual([1, 8]);
    const width = 420;
    const cropped = new Uint8Array(width * png.height);
    for (let row = 0; row < png.height; row += 1) {
        cropped.set(png.data.subarray(row * png.width, row * png.width + width), row * width);
    }
    const image = encodePnm(width, png.height, 1, cropped);
    const passes = [createTesseractPassPlan({ outputBase: '/work/out', languages: ['eng'], dpi: 300 })];

    const readModel = async () => {
        const bytes = await readFile(modelPath);
        expect(bytes.length).toBe(OCR_LANGUAGE_MODEL_BYTES.eng);
        expect(createHash('sha256').update(bytes).digest('hex')).toBe(OCR_LANGUAGE_MODEL_SHA256.eng);
        return bytes;
    };
    const loadEngine = async () => ({ module, factory });
    const desktop = createTesseractEngine({ loadEngine, loadModel: readModel });
    const servedModel = new Blob([Uint8Array.from(await readModel())]);
    const transportFault = new Error('injected model transport read failure');
    let rejectRead = true;
    const browser = createTesseractEngine({
        loadEngine,
        async loadModel() {
            if (rejectRead) {
                rejectRead = false;
                throw transportFault;
            }
            return new Uint8Array(await servedModel.arrayBuffer());
        },
    });

    const clean = words(await desktop({ image, passes }));
    expect(clean[0]?.text).toBe('wahrscheinlich');
    const [left, top, right, bottom] = clean[0]!.box;
    expect(left).toBeLessThan(right);
    expect(top).toBeLessThan(bottom);
    expect(right).toBeLessThanOrEqual(width);
    expect(bottom).toBeLessThanOrEqual(png.height);

    // Keep the P5 header and several raster rows so Leptonica reaches the pixel decoder.
    await expect(desktop({ image: image.subarray(0, width * 3), passes })).rejects.toThrow(/pixReadStreamPnm/u);
    expect(words(await desktop({ image, passes }))).toEqual(clean);

    await expect(browser({ image, passes })).rejects.toBe(transportFault);
    expect(browser.getWasmMemoryBytes()).toBe(0);
    expect(words(await browser({ image, passes }))).toEqual(clean);
});
