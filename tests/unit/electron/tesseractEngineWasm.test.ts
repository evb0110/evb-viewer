import {existsSync} from 'node:fs';
import {readFile} from 'node:fs/promises';
import {join} from 'node:path';
import {pathToFileURL} from 'node:url';
import {decode} from 'fast-png';
import {afterEach, describe, expect, it, onTestFinished, vi} from 'vitest';
import {BROWSER_OCR_ENGINE_IMAGE_PATH, BROWSER_OCR_ENGINE_TESSDATA_PATH, type IOcrPassPlan} from '@contracts/browserOcrEngine';
import type {TOcrModelCode} from '@contracts/ocrLanguages';
import {encodePnm} from '@ocr-core/ppmRaster';
import {callTesseractMain, createTesseractEngine, type IOcrEngineRequest, type TTesseractModuleFactory} from '@ocr-core/tesseractEngine';
import {buildTesseractPassArgv, createTesseractPassPlan, type ITesseractPassRequest} from '@ocr-core/tesseractRecipe';

// The shipped engine pair (scripts/build-tesseract-wasm.sh), the pinned models,
// the first word of a scanned line of print ("wahrscheinlich") and seven lines
// of Modern Greek that `ell` reads with its `grc` sub-language.
const ENGINE_DIR = join(process.cwd(), 'public/wasm');
// Runtime binary staging provides the models; a checkout without them runs only the model-free checks.
const TESSDATA_DIR = join(process.cwd(), 'resources/tesseract/tessdata');
const modelPath = (code: TOcrModelCode) => join(TESSDATA_DIR, `${code}.traineddata`);
const HAS_ENG_MODEL = existsSync(modelPath('eng'));
const HAS_GREEK_MODELS = existsSync(modelPath('ell')) && existsSync(modelPath('grc'));
const LINE_PNG = join(process.cwd(), 'native/scan-cleanup/tests/fixtures/rescue/luther-p5-wahrscheinlich-line.png');
const GREEK_PNG = join(process.cwd(), 'tests/fixtures/electron/greek-sublanguage/ell-registry-200ppi.png');

const PAGE_WIDTH = 420;

/** The line's left end, as the grayscale PGM page the engine reads. */
async function readPage() {
    const png = decode(await readFile(LINE_PNG));
    expect([png.channels, png.depth]).toEqual([1, 8]);
    const header = new TextEncoder().encode(`P5\n${PAGE_WIDTH} ${png.height}\n255\n`);
    const page = new Uint8Array(header.byteLength + PAGE_WIDTH * png.height);
    page.set(header);
    for (let row = 0; row < png.height; row += 1) {
        page.set(png.data.subarray(row * png.width, row * png.width + PAGE_WIDTH), header.byteLength + row * PAGE_WIDTH);
    }
    return page;
}

async function readGreekPage() {
    const png = decode(await readFile(GREEK_PNG));
    expect([png.channels, png.depth]).toEqual([1, 8]);
    return encodePnm(png.width, png.height, 1, png.data as Uint8Array);
}

type TModule = Awaited<ReturnType<TTesseractModuleFactory>>;

async function loadShippedEngine() {
    const [imported, module] = await Promise.all([
        import(pathToFileURL(join(ENGINE_DIR, 'evb-tesseract.mjs')).href) as Promise<{default: TTesseractModuleFactory}>,
        readFile(join(ENGINE_DIR, 'evb-tesseract.wasm')).then((bytes) => WebAssembly.compile(bytes)),
    ]);
    return {factory: imported.default, module};
}

function englishPass(outputs: ITesseractPassRequest['outputs'], overrides: Partial<ITesseractPassRequest> = {}) {
    return createTesseractPassPlan({outputBase: '/work/out', languages: ['eng'], dpi: 300, outputs, ...overrides});
}

/** Instantiates the shipped engine as `createTesseractEngine` does, for direct calls. */
async function instantiateShippedEngine({withEngModel}: {withEngModel: boolean}) {
    const engine = await loadShippedEngine();
    const module = await engine.factory({
        instantiateWasm(imports, receive) {
            void WebAssembly.instantiate(engine.module, imports).then((created) => receive(created, engine.module));
            return {};
        },
        print: () => {},
        printErr: () => {},
    });
    module.FS.mkdirTree('/work');
    if (withEngModel) {
        module.FS.writeFile(`${BROWSER_OCR_ENGINE_TESSDATA_PATH}/eng.traineddata`, new Uint8Array(await readFile(modelPath('eng'))));
    }
    return module;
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

function exists(module: TModule, path: string) {
    try {
        module.FS.readFile(path);
        return true;
    } catch {
        return false;
    }
}

/** A page's image XObjects: a text-only PDF has none. */
function countImages(pdf: Uint8Array) {
    return new TextDecoder('latin1').decode(pdf).split('/Subtype /Image').length - 1;
}

/** A request whose model is not a model: the engine starts, and Tesseract refuses to initialize. */
const UNLOADABLE_MODEL_REQUEST: IOcrEngineRequest = {
    image: encodePnm(1, 1, 1, new Uint8Array([255])),
    passes: [englishPass({tsv: true})],
};

afterEach(() => {
    vi.restoreAllMocks();
});

describe('shipped Tesseract WASM engine', () => {
    it('leaves the stack pointer where it was across 100 warm calls', {timeout: 60_000}, async () => {
        // A bare callMain leaves its argv on the stack: the leak the engine undoes.
        const bare = await instantiateShippedEngine({withEngModel: false});
        const bareStart = bare.stackSave();
        expect(bare.callMain(['--version'])).toBe(0);
        expect(bare.stackSave()).toBeLessThan(bareStart);

        const warm = await instantiateShippedEngine({withEngModel: false});
        const stackPointers = [warm.stackSave()];
        for (let call = 0; call < 100; call += 1) {
            expect(callTesseractMain(warm, ['--version'])).toBe(0);
            stackPointers.push(warm.stackSave());
        }
        expect(new Set(stackPointers)).toEqual(new Set([stackPointers[0]]));
    });

    it('leaves the stack pointer of its warm instance where it was across 100 engine calls', {timeout: 60_000}, async () => {
        const engine = await loadShippedEngine();
        const stackPointers: number[] = [];
        let instance: TModule | null = null;
        const recognize = createTesseractEngine({
            loadEngine: async () => ({
                module: engine.module,
                factory: async (options) => {
                    const created = await engine.factory(options);
                    // No model is staged here: each pass runs the shipped main as
                    // `--version`, which leaves its argv on the stack as every
                    // call does, and writes the TSV the pass reads back.
                    const callMain = created.callMain.bind(created);
                    created.callMain = () => {
                        const exitCode = callMain(['--version']);
                        created.FS.writeFile('/work/out.tsv', new Uint8Array([1]));
                        return exitCode;
                    };
                    instance = created;
                    stackPointers.push(created.stackSave());
                    return created;
                },
            }),
            loadModel: async () => new Uint8Array([1, 2, 3]),
        });
        const request: IOcrEngineRequest = {image: encodePnm(1, 1, 1, new Uint8Array([255])), passes: [englishPass({tsv: true})]};

        for (let call = 0; call < 100; call += 1) {
            await expect(recognize(request)).resolves.toEqual({passes: [{stderr: '', outputs: [new Uint8Array([1])]}]});
            stackPointers.push(instance!.stackSave());
        }

        // One instance served every call (its pointer before the first call,
        // then after each of the 100), and no call left argv on its stack.
        expect(stackPointers).toHaveLength(101);
        expect(new Set(stackPointers)).toEqual(new Set([stackPointers[0]]));
    });

    it('settles a rejected WebAssembly instantiation and runs the next request', {timeout: 60_000}, async () => {
        const engine = await loadShippedEngine();
        const loadEngine = vi.fn(async () => engine);
        const recognize = createTesseractEngine({
            loadEngine,
            loadModel: async () => new Uint8Array([1, 2, 3]),
        });
        vi.spyOn(WebAssembly, 'instantiate').mockRejectedValueOnce(new Error('injected instantiation failure'));

        await expect(recognize(UNLOADABLE_MODEL_REQUEST)).rejects.toThrow('injected instantiation failure');
        expect(recognize.getWasmMemoryBytes()).toBe(0);

        // The next request instantiates a matching pair and reaches Tesseract itself.
        await expect(recognize(UNLOADABLE_MODEL_REQUEST)).rejects.toThrow(/Tesseract exited with code/u);
        expect(loadEngine).toHaveBeenCalledTimes(2);
    });

    it('settles a factory paired with a foreign WebAssembly binary and runs once the pair matches', {timeout: 60_000}, async () => {
        const engine = await loadShippedEngine();
        // A module whose exports the factory does not know: a binary from another build.
        const foreign = new WebAssembly.Module(
            new Uint8Array([
                0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00, 0x05, 0x03, 0x01, 0x00, 0x01, 0x07, 0x05, 0x01, 0x01, 0x6d, 0x02, 0x00,
            ]),
        );
        const loadEngine = vi.fn().mockResolvedValueOnce({factory: engine.factory, module: foreign}).mockResolvedValue(engine);
        const recognize = createTesseractEngine({
            loadEngine,
            loadModel: async () => new Uint8Array([1, 2, 3]),
        });

        await expect(recognize(UNLOADABLE_MODEL_REQUEST)).rejects.not.toThrow(/Tesseract exited with code/u);
        expect(recognize.getWasmMemoryBytes()).toBe(0);

        await expect(recognize(UNLOADABLE_MODEL_REQUEST)).rejects.toThrow(/Tesseract exited with code/u);
        expect(loadEngine).toHaveBeenCalledTimes(2);
    });

    describe.runIf(HAS_ENG_MODEL)('with the English model', () => {
        it('recognizes the same page on 100 warm calls and leaves the stack pointer where it was', {timeout: 240_000}, async () => {
            const engine = await loadShippedEngine();
            const stackPointers: number[] = [];
            let instance: TModule | null = null;
            const recognize = createTesseractEngine({
                loadEngine: async () => ({
                    module: engine.module,
                    factory: async (options) => {
                        instance = await engine.factory(options);
                        stackPointers.push(instance.stackSave());
                        return instance;
                    },
                }),
                loadModel: async () => new Uint8Array(await readFile(modelPath('eng'))),
            });
            const request: IOcrEngineRequest = {image: await readPage(), passes: [englishPass({tsv: true})]};

            for (let call = 0; call < 100; call += 1) {
                const result = await recognize(request);
                expect(new TextDecoder().decode(result.passes[0]!.outputs[0])).toContain('\twahrscheinlich\n');
                stackPointers.push(instance!.stackSave());
            }

            expect(stackPointers).toHaveLength(101);
            expect(new Set(stackPointers)).toEqual(new Set([stackPointers[0]]));
        });

        it('sets per-call output parameters on every call of a reused instance', {timeout: 60_000}, async () => {
            const image = await readPage();
            const run = (module: TModule, plan: IOcrPassPlan) => {
                module.FS.writeFile(BROWSER_OCR_ENGINE_IMAGE_PATH, image);
                return callTesseractMain(module, buildTesseractPassArgv(plan, {bilevel: false}));
            };
            const fresh = await instantiateShippedEngine({withEngModel: true});
            expect(run(fresh, englishPass({pdf: true}))).toBe(0);
            const freshPdf = fresh.FS.readFile('/work/out.pdf');

            const reused = await instantiateShippedEngine({withEngModel: true});
            expect(run(reused, englishPass({tsv: true}))).toBe(0);
            expect(exists(reused, '/work/out.tsv')).toBe(true);
            reused.FS.unlink('/work/out.tsv');

            // Init does not run again on this instance, yet the TSV request ends
            // with its call and the text-only PDF request takes effect.
            expect(run(reused, englishPass({pdf: true}))).toBe(0);
            expect(exists(reused, '/work/out.tsv')).toBe(false);
            const reusedPdf = reused.FS.readFile('/work/out.pdf');
            expect(countImages(freshPdf)).toBe(0);
            expect(countImages(reusedPdf)).toBe(0);
            expect(reusedPdf.byteLength).toBe(freshPdf.byteLength);
        });
    });

    /**
     * Two recipes with one `initKey` that differ in every per-call parameter:
     * resolution, page segmentation, Sauvola thresholding and the outputs.
     */
    const alternatingPlans = (languages: string[]) => {
        const recipeA = createTesseractPassPlan({outputBase: '/work/out', languages, dpi: 300, outputs: {pdf: true, tsv: true}});
        const recipeB = createTesseractPassPlan({
            outputBase: '/work/out',
            languages,
            dpi: 200,
            options: {qualityProfile: 'poor-scan', pageSegmentationMode: 6},
            outputs: {tsv: true},
        });
        expect(recipeB.initKey).toBe(recipeA.initKey);
        return [recipeA, recipeB] as const;
    };

    async function expectWarmAlternationMatchesColdInstances(image: Uint8Array, languages: string[]) {
        // Tesseract stamps each PDF with the wall clock; a fixed clock leaves every byte to the recognition.
        vi.useFakeTimers({toFake: ['Date'], now: new Date('2026-12-01T12:00:00Z')});
        onTestFinished(() => {
            vi.useRealTimers();
        });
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
        // Each call wrote only its own outputs: A a PDF and a TSV, B a TSV alone.
        expect(warmOutputs.map((outputs) => outputs.length)).toEqual([2, 1, 2]);
        return {coldA, coldB};
    }

    describe.runIf(HAS_ENG_MODEL)('warm A -> B -> A alternation on English', () => {
        it('reads byte-identically to fresh instances', {timeout: 240_000}, async () => {
            const {coldA} = await expectWarmAlternationMatchesColdInstances(await readPage(), ['eng']);
            expect(new TextDecoder().decode(coldA[1])).toContain('\twahrscheinlich\n');
            expect(countImages(coldA[0]!)).toBe(0);
        });
    });

    describe.runIf(HAS_GREEK_MODELS)('warm A -> B -> A alternation on Greek with its grc sub-language', () => {
        it('reads byte-identically to fresh instances', {timeout: 240_000}, async () => {
            const {coldA} = await expectWarmAlternationMatchesColdInstances(await readGreekPage(), ['ell']);
            expect(new TextDecoder().decode(coldA[1])).toContain('περιγράφει');
        });
    });
});
