import { existsSync } from 'node:fs';
import { readFile } from 'node:fs/promises';
import { join } from 'node:path';
import { pathToFileURL } from 'node:url';
import { decodePng as decode } from '@scripts/lib/raster-io-codec.mjs';
import { describe, expect, it } from 'vitest';
import type { IOcrPassPlan } from '@contracts/browserOcrEngine';
import type { TOcrModelCode } from '@contracts/ocrLanguages';
import { encodePnm } from '@ocr-core/ppmRaster';
import { createTesseractEngine, type TTesseractModuleFactory } from '@ocr-core/tesseractEngine';
import { createTesseractPassPlan } from '@ocr-core/tesseractRecipe';

// The shipped engine pair (scripts/build-tesseract-wasm.sh), the pinned models,
// and seven lines of Modern Greek that `ell` reads with its `grc` sub-language.
const ENGINE_DIR = join(process.cwd(), 'public/wasm');
// CI stages both models. Only a local checkout without them can skip the OCR check.
const TESSDATA_DIR = join(process.cwd(), 'resources/tesseract/tessdata');
const modelPath = (code: TOcrModelCode) => join(TESSDATA_DIR, `${code}.traineddata`);
const HAS_GREEK_MODELS = existsSync(modelPath('ell')) && existsSync(modelPath('grc'));
const GREEK_PNG = join(process.cwd(), 'tests/fixtures/electron/greek-sublanguage/ell-registry-200ppi.png');

async function readGreekPage() {
    const png = decode(await readFile(GREEK_PNG));
    expect([png.channels, png.depth]).toEqual([1, 8]);
    return encodePnm(png.width, png.height, 1, png.data as Uint8Array);
}

async function loadShippedEngine(baseName: 'evb-tesseract' | 'evb-tesseract-threads' = 'evb-tesseract') {
    const [imported, module] = await Promise.all([
        import(pathToFileURL(join(ENGINE_DIR, `${baseName}.mjs`)).href) as Promise<{ default: TTesseractModuleFactory }>,
        readFile(join(ENGINE_DIR, `${baseName}.wasm`)).then((bytes) => WebAssembly.compile(bytes)),
    ]);
    return { factory: imported.default, module };
}

/** `plan` writing each character's box, on the same warm instance: the switch is per call. */
function withCharacterBoxes(plan: IOcrPassPlan): IOcrPassPlan {
    return { ...plan, runtime: { ...plan.runtime, hocrCharBoxes: true } };
}

/**
 * An engine over the shipped pair and the staged models that counts the
 * instances it creates.
 */
function createCountingEngine(engine: Awaited<ReturnType<typeof loadShippedEngine>>, maxThreads = 1) {
    let instances = 0;
    const recognize = createTesseractEngine({
        maxThreads,
        loadEngine: async () => ({
            module: engine.module,
            factory: async (options) => {
                instances += 1;
                return engine.factory(options);
            },
        }),
        loadModel: async (code) => new Uint8Array(await readFile(modelPath(code))),
    });
    return { recognize, instances: () => instances };
}

/**
 * Two recipes with one `initKey` that differ in every per-call parameter:
 * resolution, page segmentation, Sauvola thresholding and character boxes.
 */
const alternatingPlans = (languages: string[]) => {
    const recipeA = withCharacterBoxes(createTesseractPassPlan({ outputBase: '/work/out', languages, dpi: 300 }));
    const recipeB = createTesseractPassPlan({
        outputBase: '/work/out',
        languages,
        dpi: 200,
        options: { qualityProfile: 'poor-scan', pageSegmentationMode: 6 },
    });
    expect(recipeB.initKey).toBe(recipeA.initKey);
    return [recipeA, recipeB] as const;
};

async function expectWarmAlternationMatchesColdInstances(
    image: Uint8Array,
    languages: string[],
    options: { baseName?: 'evb-tesseract' | 'evb-tesseract-threads'; threads?: number } = {},
) {
    const baseName = options.baseName ?? 'evb-tesseract';
    const threads = options.threads ?? 1;
    const engine = await loadShippedEngine(baseName);
    const [recipeA, recipeB] = alternatingPlans(languages);
    const fresh = createCountingEngine(engine, threads);
    const warm = createCountingEngine(engine, threads);
    try {
        const coldB = (await fresh.recognize({ image, passes: [recipeB], threads })).passes[0]!.outputs;
        expect(fresh.instances()).toBe(1);

        // The first A is already a cold start. Snapshot its bytes before reusing the engine.
        const warmOutputs = [];
        for (const plan of [recipeA, recipeB, recipeA]) {
            const pass = (await warm.recognize({ image, passes: [plan], threads })).passes[0]!;
            warmOutputs.push(pass.outputs.map((bytes) => Uint8Array.from(bytes)));
        }
        expect(warm.instances()).toBe(1);
        expect(warmOutputs[1]).toEqual(coldB);
        expect(warmOutputs[2]).toEqual(warmOutputs[0]);
        if (threads > 1) {
            // Alternating thread count on the same warm instance must remain byte-identical.
            const singleThreadB = (await warm.recognize({ image, passes: [recipeB], threads: 1 })).passes[0]!.outputs;
            expect(warm.instances()).toBe(1);
            expect(singleThreadB).toEqual(coldB);
        }
        // Each call wrote only its own hOCR: A with character boxes, B down to words.
        const hocr = (outputs: Uint8Array[]) => new TextDecoder().decode(outputs[0]);
        expect(warmOutputs.map((outputs) => hocr(outputs).includes('ocrx_cinfo'))).toEqual([true, false, true]);
        return hocr(coldB);
    } finally {
        fresh.recognize.dispose();
        warm.recognize.dispose();
    }
}

describe('shipped Tesseract WASM engine', () => {
    describe.runIf(process.env.CI === 'true' || HAS_GREEK_MODELS)('warm A -> B -> A alternation on Greek with its grc sub-language', () => {
        it('reads byte-identically to fresh instances', { timeout: 240_000 }, async () => {
            const greekPage = await readGreekPage();
            const coldB = await expectWarmAlternationMatchesColdInstances(greekPage, ['ell']);
            expect(coldB).toContain('περιγράφει');
            const threadedColdB = await expectWarmAlternationMatchesColdInstances(greekPage, ['ell'], {
                baseName: 'evb-tesseract-threads',
                threads: 4,
            });
            expect(threadedColdB).toContain('περιγράφει');
        });
    });
});
