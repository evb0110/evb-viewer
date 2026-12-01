import {existsSync} from 'node:fs';
import {readFile} from 'node:fs/promises';
import {join} from 'node:path';
import {pathToFileURL} from 'node:url';
import {decode} from 'fast-png';
import {afterEach, describe, expect, it, vi} from 'vitest';
import {BROWSER_OCR_ENGINE_IMAGE_PATH, BROWSER_OCR_ENGINE_TESSDATA_PATH} from '@contracts/browserOcrEngine';
import {createTesseractEngine, type IOcrEngineRequest, type TTesseractModuleFactory} from '@ocr-core/tesseractEngine';
import {buildTesseractArgs, type ITesseractOutputs} from '@ocr-core/tesseractRecipe';

// The shipped engine pair (scripts/build-tesseract-wasm.sh), the pinned English
// model, and the first word of a scanned line of print ("wahrscheinlich").
const ENGINE_DIR = join(process.cwd(), 'public/wasm');
// Runtime binary staging provides the model; a checkout without it runs only the model-free checks.
const ENG_MODEL = join(process.cwd(), 'resources/tesseract/tessdata/eng.traineddata');
const HAS_ENG_MODEL = existsSync(ENG_MODEL);
const LINE_PNG = join(process.cwd(), 'native/scan-cleanup/tests/fixtures/rescue/luther-p5-wahrscheinlich-line.png');

const PAGE_WIDTH = 420;

/** Runs the engine's main to completion without a page or a model. */
const VERSION_REQUEST: IOcrEngineRequest = {
    image: new Uint8Array(),
    models: [],
    passes: [{args: ['--version'], outputs: []}],
};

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

type TModule = Awaited<ReturnType<TTesseractModuleFactory>>;

async function loadShippedEngine() {
    const [imported, module] = await Promise.all([
        import(pathToFileURL(join(ENGINE_DIR, 'evb-tesseract.mjs')).href) as Promise<{default: TTesseractModuleFactory}>,
        readFile(join(ENGINE_DIR, 'evb-tesseract.wasm')).then((bytes) => WebAssembly.compile(bytes)),
    ]);
    return {factory: imported.default, module};
}

function passFor(outputs: ITesseractOutputs) {
    return {
        args: buildTesseractArgs({
            imagePath: BROWSER_OCR_ENGINE_IMAGE_PATH,
            outputBase: '/work/out',
            languages: ['eng'],
            tessdataPath: BROWSER_OCR_ENGINE_TESSDATA_PATH,
            dpi: 300,
            outputs,
        }),
        outputs: [...(outputs.tsv ? ['/work/out.tsv'] : []), ...(outputs.pdf ? ['/work/out.pdf'] : [])],
    };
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
        module.FS.writeFile(`${BROWSER_OCR_ENGINE_TESSDATA_PATH}/eng.traineddata`, new Uint8Array(await readFile(ENG_MODEL)));
    }
    return module;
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

afterEach(() => {
    vi.restoreAllMocks();
});

describe('shipped Tesseract WASM engine', () => {
    it('leaves the stack pointer where it was across 100 warm calls', {timeout: 60_000}, async () => {
        const engine = await loadShippedEngine();
        // A bare callMain leaves its argv on the stack: the leak the engine undoes.
        const bare = await instantiateShippedEngine({withEngModel: false});
        const bareStart = bare.stackSave();
        expect(bare.callMain(['--version'])).toBe(0);
        expect(bare.stackSave()).toBeLessThan(bareStart);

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
            loadModel: () => Promise.reject(new Error('no model is read')),
        });
        for (let call = 0; call < 100; call += 1) {
            await recognize(VERSION_REQUEST);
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
            loadModel: () => Promise.reject(new Error('no model is read')),
        });
        vi.spyOn(WebAssembly, 'instantiate').mockRejectedValueOnce(new Error('injected instantiation failure'));

        await expect(recognize(VERSION_REQUEST)).rejects.toThrow('injected instantiation failure');
        expect(recognize.getWasmMemoryBytes()).toBe(0);

        await expect(recognize(VERSION_REQUEST)).resolves.toEqual({passes: [{stderr: '', outputs: []}]});
        expect(recognize.getWasmMemoryBytes()).toBeGreaterThan(0);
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
            loadModel: () => Promise.reject(new Error('no model is read')),
        });

        await expect(recognize(VERSION_REQUEST)).rejects.toThrow();
        expect(recognize.getWasmMemoryBytes()).toBe(0);

        await expect(recognize(VERSION_REQUEST)).resolves.toEqual({passes: [{stderr: '', outputs: []}]});
        expect(recognize.getWasmMemoryBytes()).toBeGreaterThan(0);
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
                loadModel: async () => new Uint8Array(await readFile(ENG_MODEL)),
            });
            const request: IOcrEngineRequest = {image: await readPage(), models: ['eng'], passes: [passFor({tsv: true})]};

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
            const run = (module: TModule, outputs: ITesseractOutputs) => {
                module.FS.writeFile(BROWSER_OCR_ENGINE_IMAGE_PATH, image);
                const stackPointer = module.stackSave();
                try {
                    return module.callMain(passFor(outputs).args);
                } finally {
                    module.stackRestore(stackPointer);
                }
            };
            const fresh = await instantiateShippedEngine({withEngModel: true});
            expect(run(fresh, {pdf: true})).toBe(0);
            const freshPdf = fresh.FS.readFile('/work/out.pdf');

            const reused = await instantiateShippedEngine({withEngModel: true});
            expect(run(reused, {tsv: true})).toBe(0);
            expect(exists(reused, '/work/out.tsv')).toBe(true);
            reused.FS.unlink('/work/out.tsv');

            // Init does not run again on this instance, yet the TSV request ends
            // with its call and the text-only PDF request takes effect.
            expect(run(reused, {pdf: true})).toBe(0);
            expect(exists(reused, '/work/out.tsv')).toBe(false);
            const reusedPdf = reused.FS.readFile('/work/out.pdf');
            expect(countImages(freshPdf)).toBe(0);
            expect(countImages(reusedPdf)).toBe(0);
            expect(reusedPdf.byteLength).toBe(freshPdf.byteLength);
        });
    });
});
