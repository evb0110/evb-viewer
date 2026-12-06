import {existsSync} from 'node:fs';
import {readFile} from 'node:fs/promises';
import {join} from 'node:path';
import {pathToFileURL} from 'node:url';
import {decode} from 'fast-png';
import {describe, expect, it} from 'vitest';
import type {IOcrPassPlan} from '@contracts/browserOcrEngine';
import type {TOcrModelCode} from '@contracts/ocrLanguages';
import {encodePnm} from '@ocr-core/ppmRaster';
import {createTesseractEngine, type TTesseractModuleFactory} from '@ocr-core/tesseractEngine';
import {createTesseractPassPlan} from '@ocr-core/tesseractRecipe';

// The shipped engine pair (scripts/build-tesseract-wasm.sh), the pinned models,
// and seven lines of Modern Greek that `ell` reads with its `grc` sub-language.
const ENGINE_DIR = join(process.cwd(), 'public/wasm');
// Runtime binary staging provides the models; a checkout without them skips the OCR check.
const TESSDATA_DIR = join(process.cwd(), 'resources/tesseract/tessdata');
const modelPath = (code: TOcrModelCode) => join(TESSDATA_DIR, `${code}.traineddata`);
const HAS_GREEK_MODELS = existsSync(modelPath('ell')) && existsSync(modelPath('grc'));
const GREEK_PNG = join(process.cwd(), 'tests/fixtures/electron/greek-sublanguage/ell-registry-200ppi.png');

async function readGreekPage() {
    const png = decode(await readFile(GREEK_PNG));
    expect([png.channels, png.depth]).toEqual([1, 8]);
    return encodePnm(png.width, png.height, 1, png.data as Uint8Array);
}

async function loadShippedEngine() {
    const [imported, module] = await Promise.all([
        import(pathToFileURL(join(ENGINE_DIR, 'evb-tesseract.mjs')).href) as Promise<{default: TTesseractModuleFactory}>,
        readFile(join(ENGINE_DIR, 'evb-tesseract.wasm')).then((bytes) => WebAssembly.compile(bytes)),
    ]);
    return {factory: imported.default, module};
}

/** `plan` writing each character's box, on the same warm instance: the switch is per call. */
function withCharacterBoxes(plan: IOcrPassPlan): IOcrPassPlan {
    return {...plan, runtime: {...plan.runtime, hocrCharBoxes: true}};
}

/**
 * An engine over the shipped pair and the staged models that counts the
 * instances it creates.
 */
function createCountingEngine(engine: Awaited<ReturnType<typeof loadShippedEngine>>) {
    let instances = 0;
    const recognize = createTesseractEngine({
        loadEngine: async () => ({
            module: engine.module,
            factory: async (options) => {
                instances += 1;
                return engine.factory(options);
            },
        }),
        loadModel: async (code) => new Uint8Array(await readFile(modelPath(code))),
    });
    return {recognize, instances: () => instances};
}

/**
 * Two recipes with one `initKey` that differ in every per-call parameter:
 * resolution, page segmentation, Sauvola thresholding and character boxes.
 */
const alternatingPlans = (languages: string[]) => {
    const recipeA = withCharacterBoxes(createTesseractPassPlan({outputBase: '/work/out', languages, dpi: 300}));
    const recipeB = createTesseractPassPlan({
        outputBase: '/work/out',
        languages,
        dpi: 200,
        options: {qualityProfile: 'poor-scan', pageSegmentationMode: 6},
    });
    expect(recipeB.initKey).toBe(recipeA.initKey);
    return [recipeA, recipeB] as const;
};

async function expectWarmAlternationMatchesColdInstances(image: Uint8Array, languages: string[]) {
    const engine = await loadShippedEngine();
    const [recipeA, recipeB] = alternatingPlans(languages);
    const cold = async (plan: IOcrPassPlan) => {
        const fresh = createCountingEngine(engine);
        const result = await fresh.recognize({image, passes: [plan]});
        expect(fresh.instances()).toBe(1);
        return result.passes[0]!.outputs;
    };
    const coldA = await cold(recipeA);
    const coldB = await cold(recipeB);

    const warm = createCountingEngine(engine);
    const sequence = [recipeA, recipeB, recipeA];
    const warmOutputs = [];
    for (const plan of sequence) {
        warmOutputs.push((await warm.recognize({image, passes: [plan]})).passes[0]!.outputs);
    }

    // One instance served A -> B -> A, and every output is byte-identical to a fresh instance's.
    expect(warm.instances()).toBe(1);
    expect(warmOutputs).toEqual([coldA, coldB, coldA]);
    // Each call wrote only its own hOCR: A with character boxes, B down to words.
    const hocr = (outputs: Uint8Array[]) => new TextDecoder().decode(outputs[0]);
    expect(warmOutputs.map((outputs) => hocr(outputs).includes('ocrx_cinfo'))).toEqual([true, false, true]);
    return {coldA: hocr(coldA), coldB: hocr(coldB)};
}

describe('shipped Tesseract WASM engine', () => {
    describe.runIf(HAS_GREEK_MODELS)('warm A -> B -> A alternation on Greek with its grc sub-language', () => {
        it('reads byte-identically to fresh instances', {timeout: 240_000}, async () => {
            const {coldB} = await expectWarmAlternationMatchesColdInstances(await readGreekPage(), ['ell']);
            expect(coldB).toContain('περιγράφει');
        });
    });
});
